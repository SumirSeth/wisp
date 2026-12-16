mod framing;
mod manifest;
mod supervisor;
mod transport;

use framing::{read_message, write_message};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use supervisor::Worker;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
pub(crate) use wisp_plugin_api::PluginId as Id;
pub(crate) use wisp_plugin_api::lifecycle::Revision;
use wisp_plugin_api::{Action, DockView};

const MAX_ENABLED: usize = 8;

pub(crate) fn enabled_ids(config: &BTreeMap<String, bool>) -> impl Iterator<Item = Id> {
    config
        .iter()
        .filter_map(|(name, enabled)| enabled.then(|| Id::parse(name)).flatten())
        .take(MAX_ENABLED)
}

/// Plugins that change how Wisp draws parts it already has. They run no process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Presenters {
    pub tray_list: bool,
    /// Labelled dock buttons, with the package's widest button if it set one.
    pub labelled_icons: Option<Option<u16>>,
}

fn disabled() -> bool {
    std::env::args_os().any(|arg| arg == "--no-plugins")
}

/// Reads the manifests of enabled plugins. Presenters are returned; the rest
/// stay in the map the host uses to start dock sections, so a package that
/// cannot be read still reports its error from the plugin thread.
pub(crate) fn resolve(config: &BTreeMap<String, bool>, data: &Path) -> (BTreeMap<String, bool>, Presenters) {
    let mut presenters = Presenters::default();
    if disabled() {
        return (config.clone(), presenters);
    }
    let mut sections = config.clone();
    for id in enabled_ids(config) {
        match manifest::contribution(data, id) {
            Ok(manifest::Contribution::TrayList) => presenters.tray_list = true,
            Ok(manifest::Contribution::LabelledIcons { max_width }) => presenters.labelled_icons = Some(max_width),
            Ok(manifest::Contribution::DockSection { .. }) | Err(_) => continue,
        }
        sections.remove(id.as_str());
    }
    (sections, presenters)
}

pub(crate) struct View {
    pub revision: Revision,
    pub body: DockView,
}

#[allow(clippy::large_enum_variant)] // The mailbox holds exactly one inline view.
enum Update {
    View(Revision, Option<DockView>),
    Clear,
}

struct Mailbox {
    hwnd: isize,
    state: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    update: Option<Update>,
    posted: bool,
    closed: bool,
    finished: bool,
    abandoned: bool,
}

impl Mailbox {
    fn notify(&self) -> bool {
        if self.hwnd == 0 {
            return false;
        }
        unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                crate::messages::WM_PLUGINS_CHANGED,
                WPARAM(0),
                LPARAM(0),
            )
            .is_ok()
        }
    }

    fn publish(&self, value: Update) {
        self.update(value, || self.notify());
    }

    fn finish(&self) {
        let mut state = self.state.lock().unwrap();
        state.finished = true;
        if state.closed && !state.abandoned {
            self.notify();
        }
    }

    fn abandon(&self) {
        self.state.lock().unwrap().abandoned = true;
    }

    fn finished(&self) -> bool {
        self.state.lock().unwrap().finished
    }

    fn update(&self, value: Update, notify: impl FnOnce() -> bool) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            state.update = Some(value);
            if !state.posted {
                state.posted = notify();
            }
        }
    }

    fn take(&self) -> Option<Update> {
        let mut state = self.state.lock().unwrap();
        state.posted = false;
        state.update.take()
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        if state.finished && !state.abandoned {
            self.notify();
        }
    }
}

#[derive(Default)]
pub(crate) struct Host {
    workers: BTreeMap<Id, Worker>,
    closing: BTreeMap<Id, Worker>,
    waiting: BTreeMap<Id, PathBuf>,
    sections: Vec<(Id, u8)>,
    /// A fixed view for screenshots, shown without a companion.
    still: Option<(Id, View)>,
}

impl Host {
    pub(crate) fn configure(
        &mut self,
        hwnd: HWND,
        config: &BTreeMap<String, bool>,
        data: impl FnOnce() -> std::path::PathBuf,
    ) -> bool {
        self.configure_with(config, disabled, |root, id| Worker::start(hwnd, root, id), data)
    }

    fn configure_with(
        &mut self,
        config: &BTreeMap<String, bool>,
        off: impl FnOnce() -> bool,
        mut start: impl FnMut(&Path, Id) -> Option<Worker>,
        data: impl FnOnce() -> std::path::PathBuf,
    ) -> bool {
        let mut ids = enabled_ids(config).peekable();
        let wanted: Vec<_> = if ids.peek().is_none() || off() {
            Vec::new()
        } else {
            ids.collect()
        };
        self.closing.retain(|_, worker| !worker.finished());
        self.waiting.retain(|id, _| wanted.contains(id));
        self.workers.retain(|_, worker| !worker.finished());
        if self.workers.keys().any(|id| !wanted.contains(id)) {
            let retiring: Vec<_> = self.workers.keys().copied().filter(|id| !wanted.contains(id)).collect();
            for id in retiring {
                let worker = self.workers.remove(&id).unwrap();
                worker.stop();
                self.closing.insert(id, worker);
            }
        }
        let len = self.sections.len();
        let still = self.still.as_ref().map(|(id, _)| *id);
        self.sections
            .retain(|(id, _)| self.workers.contains_key(id) || still == Some(*id));
        let root = std::cell::OnceCell::new();
        let mut data = Some(data);
        for id in wanted {
            if self.workers.contains_key(&id) {
                continue;
            }
            let root = root.get_or_init(|| data.take().unwrap()());
            if self.closing.contains_key(&id) {
                self.waiting.insert(id, root.clone());
            } else {
                self.waiting.remove(&id);
                if let Some(worker) = start(root, id) {
                    self.workers.insert(id, worker);
                }
            }
        }
        len != self.sections.len()
    }

    pub(crate) fn take_updates(&mut self, hwnd: HWND) -> (bool, bool) {
        self.closing.retain(|_, worker| !worker.finished());
        self.waiting.retain(|id, root| {
            if self.closing.contains_key(id) {
                return true;
            }
            if let Some(worker) = Worker::start(hwnd, root, *id) {
                self.workers.insert(*id, worker);
            }
            false
        });
        let mut changed = false;
        let mut layout = false;
        for (id, worker) in &mut self.workers {
            if let Some(update) = worker.mailbox.take() {
                let value = match update {
                    Update::View(revision, Some(body)) => Some(View { revision, body }),
                    Update::View(_, None) | Update::Clear => None,
                };
                changed |= value.as_ref().map(|view| &view.body) != worker.view.as_ref().map(|view| &view.body);
                worker.view = value;
            }
            let count = worker.view.as_ref().map_or(0, |view| view.body.buttons().len() as u8);
            match self.sections.iter().position(|(key, _)| key == id) {
                Some(index) if count == 0 => {
                    self.sections.remove(index);
                    layout = true;
                }
                Some(index) => {
                    layout |= self.sections[index].1 != count;
                    self.sections[index].1 = count;
                }
                None if count > 0 => {
                    self.sections.push((*id, count));
                    layout = true;
                }
                None => {}
            }
        }
        (changed, layout)
    }

    pub(crate) fn sections(&self) -> &[(Id, u8)] {
        &self.sections
    }

    pub(crate) fn view(&self, id: Id) -> Option<&View> {
        match self.workers.get(&id) {
            Some(worker) => worker.view.as_ref(),
            None => self.still.as_ref().filter(|(key, _)| *key == id).map(|(_, view)| view),
        }
    }

    /// Shows `body` for `id` without starting a companion. Screenshot runs only.
    pub(crate) fn show_still(&mut self, id: Id, body: DockView) -> bool {
        let count = body.buttons().len() as u8;
        let revision = Revision {
            generation: 0,
            number: wisp_plugin_api::Number::MIN,
        };
        self.still = Some((id, View { revision, body }));
        let fresh = !self.sections.iter().any(|(key, _)| *key == id);
        if fresh {
            self.sections.push((id, count));
        }
        fresh
    }

    pub(crate) fn activate(&self, id: Id, revision: Revision, action: Action) -> bool {
        let Some(worker) = self.workers.get(&id) else {
            return false;
        };
        if !worker
            .view
            .as_ref()
            .is_some_and(|view| view.revision == revision && view.body.has_action(action))
        {
            return false;
        }
        match action {
            Action::OpenNow => true,
            Action::Plugin(action) => {
                worker.activate(revision, action);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presenters_leave_the_host_and_sections_stay() {
        let data = tempfile::tempdir().unwrap();
        let write = |id: &str, body: &str| {
            let folder = data.path().join("plugins").join(id);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("plugin.toml"), format!("id = '{id}'\napi = '0.1'\n{body}")).unwrap();
        };
        write("tray-list@wisp", "extension = 'tray-flyout'\npresentation = 'list'");
        write(
            "labelled-icons@wisp",
            "extension = 'dock-apps'\npresentation = 'labelled'\nmax-width = 120",
        );
        write(
            "media@wisp",
            "extension = 'dock-section'\nexecutable = 'wisp-media.exe'",
        );
        write("broken@wisp", "extension = 'tray-flyout'");
        let config = BTreeMap::from(
            [
                "tray-list@wisp",
                "labelled-icons@wisp",
                "media@wisp",
                "broken@wisp",
                "missing@wisp",
            ]
            .map(|id| (id.into(), true)),
        );
        let (sections, presenters) = resolve(&config, data.path());
        assert_eq!(
            presenters,
            Presenters {
                tray_list: true,
                labelled_icons: Some(Some(120)),
            }
        );
        assert_eq!(
            sections.keys().map(String::as_str).collect::<Vec<_>>(),
            ["broken@wisp", "media@wisp", "missing@wisp"]
        );
        let (_, off) = resolve(&BTreeMap::from([("tray-list@wisp".into(), false)]), data.path());
        assert_eq!(off, Presenters::default());
    }

    #[test]
    fn disabled_plugins_never_reach_the_worker_or_filesystem() {
        let mut host = Host::default();
        for config in [BTreeMap::new(), BTreeMap::from([("media@wisp".into(), false)])] {
            assert!(!host.configure_with(
                &config,
                || panic!("checked the flag"),
                |_, _| panic!("started a worker"),
                || panic!("read the plugin directory")
            ));
        }
        assert!(!host.configure_with(
            &BTreeMap::from([("media@wisp".into(), true)]),
            || true,
            |_, _| panic!("started a worker"),
            || panic!("read the plugin directory")
        ));
        assert!(host.workers.is_empty());
        assert!(host.sections().is_empty());
    }

    #[test]
    fn mailbox_coalesces_and_posts_again_only_after_drain() {
        let mailbox = Mailbox {
            hwnd: 0,
            state: Mutex::default(),
        };
        let view = |number| {
            Update::View(
                Revision {
                    generation: 1,
                    number: wisp_plugin_api::Number::new(number).unwrap(),
                },
                None,
            )
        };
        mailbox.update(view(1), || true);
        mailbox.update(view(2), || panic!("posted twice"));
        assert!(matches!(mailbox.take(), Some(Update::View(revision, None)) if revision.number.get() == 2));
        mailbox.update(Update::Clear, || true);
        assert!(matches!(mailbox.take(), Some(Update::Clear)));
        mailbox.close();
        mailbox.update(view(3), || panic!("posted after close"));
        assert!(mailbox.take().is_none());
    }
}

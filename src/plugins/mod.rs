mod framing;
mod manifest;
pub(crate) mod settings;
pub(crate) mod store;
mod supervisor;
mod transport;

use framing::{read_message, write_message};
pub(crate) use manifest::{InstalledPackage, create_plugins_dir, installed};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroI16;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};
use supervisor::Worker;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
pub(crate) use wisp_plugin_api::PluginId as Id;
pub(crate) use wisp_plugin_api::lifecycle::Revision;
use wisp_plugin_api::{Action, DockView};

pub(crate) fn enabled_ids(config: &BTreeMap<String, bool>) -> impl Iterator<Item = Id> {
    config
        .iter()
        .filter_map(|(name, enabled)| enabled.then(|| Id::parse(name)).flatten())
}

/// Plugins that change how Wisp draws parts it already has. They run no process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Presenters {
    pub tray_list: Option<Option<u16>>,
    /// Labelled dock buttons, with the package's widest button if it set one.
    pub labelled_icons: Option<Option<u16>>,
}

pub(crate) fn disabled() -> bool {
    std::env::args_os().any(|arg| arg == "--no-plugins")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    MissingPackage,
    InvalidPackage,
    Incompatible,
    CouldNotStart,
    StoppedResponding,
    Stopped,
}

impl Status {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::MissingPackage => "Not installed",
            Self::InvalidPackage => "Invalid plugin package",
            Self::Incompatible => "Needs a different Wisp version",
            Self::CouldNotStart => "Couldn't start",
            Self::StoppedResponding => "Stopped responding",
            Self::Stopped => "Stopped",
        }
    }

    fn worker_failure(ready: bool, kind: std::io::ErrorKind) -> Self {
        match (ready, kind) {
            (false, _) => Self::CouldNotStart,
            (true, std::io::ErrorKind::TimedOut) => Self::StoppedResponding,
            (true, _) => Self::Stopped,
        }
    }
}

pub(crate) struct ListingRow<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub enabled: bool,
    pub status: Option<Status>,
}

pub(crate) fn listing<'a>(
    installed: &'a BTreeMap<String, InstalledPackage>,
    config: &'a BTreeMap<String, bool>,
    runtime: &BTreeMap<Id, Status>,
) -> Vec<ListingRow<'a>> {
    let mut rows: Vec<_> = installed
        .iter()
        .map(|(id, package)| {
            let enabled = config.get(id).copied().unwrap_or(false);
            let runtime_status = || {
                Id::parse(id)
                    .filter(|_| enabled)
                    .and_then(|id| runtime.get(&id).copied())
            };
            ListingRow {
                id,
                name: &package.name,
                description: &package.description,
                enabled,
                status: package.status.or_else(runtime_status),
            }
        })
        .collect();
    rows.extend(config.iter().filter_map(|(id, &enabled)| {
        (enabled && !installed.contains_key(id)).then_some(ListingRow {
            id,
            name: id,
            description: "",
            enabled,
            status: Some(Status::MissingPackage),
        })
    }));
    rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.id));
    rows
}

/// Reads the manifests of enabled plugins. Presenters are returned; the rest
/// stay in the map the host uses to start dock sections, so a package that
/// cannot be read still reports its error from the plugin thread.
pub(crate) fn resolve(
    config: &BTreeMap<String, bool>,
    saved: &settings::ConfigValues,
    data: &Path,
) -> (BTreeMap<String, bool>, Presenters) {
    let mut presenters = Presenters::default();
    if disabled() {
        return (config.clone(), presenters);
    }
    let mut sections = config.clone();
    for id in enabled_ids(config) {
        let Ok(package) = manifest::package(data, id) else {
            continue;
        };
        let width = package
            .settings
            .iter()
            .find(|setting| setting.key == "max-width")
            .and_then(|setting| match setting.value(saved.get(id.as_str())) {
                settings::Value::Number(width) => u16::try_from(*width).ok().filter(|width| *width > 0),
                _ => None,
            });
        match package.contribution {
            Ok(manifest::Contribution::TrayList) => presenters.tray_list = Some(width),
            Ok(manifest::Contribution::LabelledIcons { max_width }) => {
                presenters.labelled_icons = Some(width.or(max_width));
            }
            Ok(manifest::Contribution::DockSection { .. }) | Err(_) => continue,
        }
        sections.remove(id.as_str());
    }
    (sections, presenters)
}

/// A dock section's parts: its card, if it has one, then its buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slots {
    pub id: Id,
    pub parts: u8,
    pub card: bool,
}

impl Slots {
    fn of(id: Id, body: &DockView) -> Self {
        Self {
            id,
            parts: body.parts() as u8,
            card: body.card.is_some(),
        }
    }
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
    hwnd: AtomicIsize,
    state: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    update: Option<Update>,
    attention: Option<bool>,
    posted: bool,
    closed: bool,
    finished: bool,
    abandoned: bool,
    ready: bool,
    failure: Option<Status>,
}

impl Mailbox {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: AtomicIsize::new(hwnd.0 as isize),
            state: Mutex::default(),
        }
    }

    fn retarget(&self, hwnd: HWND) {
        let mut state = self.state.lock().unwrap();
        self.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);
        state.posted = (state.update.is_some() || state.attention.is_some() || state.finished) && self.notify();
    }

    fn notify(&self) -> bool {
        let hwnd = self.hwnd.load(Ordering::Relaxed);
        if hwnd == 0 {
            return false;
        }
        unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut _)),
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
            if matches!(value, Update::View(..)) {
                state.ready = true;
                state.failure = None;
            }
            if matches!(value, Update::Clear | Update::View(_, None)) {
                state.attention = Some(false);
            }
            state.update = Some(value);
            if !state.posted {
                state.posted = notify();
            }
        }
    }

    fn attention(&self, active: bool) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            state.attention = Some(active);
            if !state.posted {
                state.posted = self.notify();
            }
        }
    }

    fn take_updates(&self) -> (Option<Update>, Option<bool>) {
        let mut state = self.state.lock().unwrap();
        state.posted = false;
        (state.update.take(), state.attention.take())
    }

    #[cfg(test)]
    fn take(&self) -> Option<Update> {
        self.take_updates().0
    }

    fn starting(&self) {
        self.state.lock().unwrap().ready = false;
    }

    fn fail(&self, kind: std::io::ErrorKind) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            state.failure = Some(Status::worker_failure(state.ready, kind));
        }
    }

    fn failure(&self) -> Option<Status> {
        self.state.lock().unwrap().failure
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
    sections: Vec<Slots>,
    /// A fixed view for screenshots, shown without a companion.
    still: Option<(Id, View)>,
    failed_starts: BTreeSet<Id>,
    settings: settings::ConfigValues,
}

impl Host {
    pub(crate) fn configure(
        &mut self,
        hwnd: HWND,
        config: &BTreeMap<String, bool>,
        settings: settings::ConfigValues,
        data: impl FnOnce() -> PathBuf,
    ) -> bool {
        let changed = self.configure_with(
            config,
            disabled,
            |root, id| Worker::start(hwnd, root, id, settings.get(id.as_str()).cloned()),
            data,
        );
        for (id, worker) in &self.workers {
            worker.update_settings(settings.get(id.as_str()));
        }
        self.settings = settings;
        changed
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
        self.failed_starts.clear();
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
            .retain(|slots| self.workers.contains_key(&slots.id) || still == Some(slots.id));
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
                } else {
                    self.failed_starts.insert(id);
                }
            }
        }
        len != self.sections.len()
    }

    pub(crate) fn retarget(&self, hwnd: HWND) {
        for worker in self.workers.values().chain(self.closing.values()) {
            worker.mailbox.retarget(hwnd);
        }
    }

    pub(crate) fn take_updates(&mut self, hwnd: HWND) -> (bool, bool) {
        self.closing.retain(|_, worker| !worker.finished());
        self.waiting.retain(|id, root| {
            if self.closing.contains_key(id) {
                return true;
            }
            if let Some(worker) = Worker::start(hwnd, root, *id, self.settings.get(id.as_str()).cloned()) {
                self.workers.insert(*id, worker);
            } else {
                self.failed_starts.insert(*id);
            }
            false
        });
        let mut changed = false;
        let mut layout = false;
        for (id, worker) in &mut self.workers {
            let (update, attention) = worker.mailbox.take_updates();
            if let Some(update) = update {
                let value = match update {
                    Update::View(revision, Some(body)) => Some(View { revision, body }),
                    Update::View(_, None) | Update::Clear => None,
                };
                changed |= value.as_ref().map(|view| &view.body) != worker.view.as_ref().map(|view| &view.body);
                worker.view = value;
            }
            if let Some(attention) = attention {
                changed |= worker.attention != attention;
                worker.attention = attention;
            }
            let slots = worker.view.as_ref().map(|view| Slots::of(*id, &view.body));
            match (self.sections.iter().position(|section| section.id == *id), slots) {
                (Some(index), None) => {
                    self.sections.remove(index);
                    layout = true;
                }
                (Some(index), Some(slots)) => {
                    layout |= self.sections[index] != slots;
                    self.sections[index] = slots;
                }
                (None, Some(slots)) => {
                    self.sections.push(slots);
                    layout = true;
                }
                (None, None) => {}
            }
        }
        (changed, layout)
    }

    pub(crate) fn failures(&self) -> BTreeMap<Id, Status> {
        self.failed_starts
            .iter()
            .map(|id| (*id, Status::CouldNotStart))
            .chain(
                self.workers
                    .iter()
                    .filter_map(|(id, worker)| worker.mailbox.failure().map(|failure| (*id, failure))),
            )
            .collect()
    }

    pub(crate) fn sections(&self) -> &[Slots] {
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
        let slots = Slots::of(id, &body);
        let revision = Revision {
            generation: 0,
            number: wisp_plugin_api::Number::MIN,
        };
        self.still = Some((id, View { revision, body }));
        let fresh = !self.sections.iter().any(|section| section.id == id);
        if fresh {
            self.sections.push(slots);
        }
        fresh
    }

    pub(crate) fn attention(&self, id: Id) -> bool {
        self.workers.get(&id).is_some_and(|worker| worker.attention)
    }

    pub(crate) fn has_attention(&self) -> bool {
        self.workers.values().any(|worker| worker.attention)
    }

    pub(crate) fn acknowledge(&mut self, id: Id) -> bool {
        self.workers
            .get_mut(&id)
            .is_some_and(|worker| std::mem::take(&mut worker.attention))
    }

    pub(crate) fn scroll(&self, id: Id, part: u8, notches: Option<NonZeroI16>) -> bool {
        let Some(worker) = self.workers.get(&id) else {
            return false;
        };
        let Some(view) = &worker.view else {
            return false;
        };
        let Some(Action::Scroll(action)) = view.body.action_at(usize::from(part)) else {
            return false;
        };
        if let Some(notches) = notches {
            worker.scroll(view.revision, part, action, notches);
        }
        true
    }

    pub(crate) fn menu(&self, id: Id, revision: Revision, action: Action) -> bool {
        let Some(worker) = self.workers.get(&id) else {
            return false;
        };
        if !worker.view.as_ref().is_some_and(|view| {
            view.revision.generation == revision.generation && view.body.menu.iter().any(|item| item.action == action)
        }) {
            return false;
        }
        match action {
            Action::OpenNow => self.activate(id, revision, action),
            Action::Plugin(action) => {
                worker.menu(revision, action);
                false
            }
            Action::Scroll(_) => false,
        }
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
            Action::Scroll(_) => false,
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
    fn lists_every_enabled_package() {
        let config = BTreeMap::from_iter((0..12).map(|i| (format!("plugin{i}@wisp"), true)));
        assert_eq!(enabled_ids(&config).count(), 12);
    }

    #[test]
    fn lists_installed_packages_and_only_enabled_missing_packages() {
        let data = tempfile::tempdir().unwrap();
        let write = |id: &str, manifest: &str| {
            let folder = data.path().join("plugins").join(id);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("plugin.toml"), manifest).unwrap();
        };
        write(
            "tray@wisp",
            "id = 'tray@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\nname = 'Alpha'",
        );
        write(
            "other@wisp",
            "id = 'other@wisp'\napi = '0.3'\nextension = 'tray-flyout'\npresentation = 'list'\nname = 'Other'",
        );
        write("broken@wisp", "invalid");
        write("invalid-folder", "invalid");
        std::fs::create_dir_all(data.path().join("plugins/no-manifest@wisp")).unwrap();
        let packages = installed(data.path());
        let config = BTreeMap::from([
            ("other@wisp".into(), true),
            ("missing@wisp".into(), true),
            ("disabled@wisp".into(), false),
        ]);
        let rows = listing(&packages, &config, &BTreeMap::new());
        assert_eq!(
            rows.iter()
                .map(|row| (row.id, row.name, row.enabled, row.status))
                .collect::<Vec<_>>(),
            [
                ("tray@wisp", "Alpha", false, None),
                ("broken@wisp", "broken@wisp", false, Some(Status::InvalidPackage)),
                ("invalid-folder", "invalid-folder", false, Some(Status::InvalidPackage)),
                ("missing@wisp", "missing@wisp", true, Some(Status::MissingPackage)),
                ("other@wisp", "Other", true, Some(Status::Incompatible)),
            ],
        );
    }

    #[test]
    fn reports_worker_failures_until_the_next_view() {
        use std::io::ErrorKind;
        let mailbox = Mailbox::new(HWND::default());
        mailbox.fail(ErrorKind::TimedOut);
        assert_eq!(mailbox.failure().unwrap().message(), "Couldn't start");
        mailbox.starting();
        assert_eq!(mailbox.failure(), Some(Status::CouldNotStart));
        let revision = Revision {
            generation: 1,
            number: wisp_plugin_api::Number::new(1).unwrap(),
        };
        mailbox.publish(Update::View(revision, None));
        assert_eq!(mailbox.failure(), None);
        mailbox.fail(ErrorKind::TimedOut);
        assert_eq!(mailbox.failure().unwrap().message(), "Stopped responding");
        mailbox.fail(ErrorKind::BrokenPipe);
        assert_eq!(mailbox.failure().unwrap().message(), "Stopped");
    }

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
        let (sections, presenters) = resolve(&config, &BTreeMap::new(), data.path());
        assert_eq!(
            presenters,
            Presenters {
                tray_list: Some(None),
                labelled_icons: Some(Some(120)),
            }
        );
        assert_eq!(
            sections.keys().map(String::as_str).collect::<Vec<_>>(),
            ["broken@wisp", "media@wisp", "missing@wisp"]
        );
        std::fs::write(
            data.path().join("plugins/tray-list@wisp/plugin.toml"),
            include_str!("../../tests/fixtures/plugins/tray-list@wisp/plugin.toml"),
        )
        .unwrap();
        std::fs::write(
            data.path().join("plugins/labelled-icons@wisp/plugin.toml"),
            include_str!("../../tests/fixtures/plugins/labelled-icons@wisp/plugin.toml")
                .replace("\n[[setting]]", "\nmax-width = 120\n[[setting]]"),
        )
        .unwrap();
        let values = settings::ConfigValues::from([
            (
                "tray-list@wisp".into(),
                settings::Values::from([("max-width".into(), settings::Value::Number(320))]),
            ),
            (
                "labelled-icons@wisp".into(),
                settings::Values::from([("max-width".into(), settings::Value::Number(170))]),
            ),
        ]);
        let (_, updated) = resolve(&config, &values, data.path());
        assert_eq!(updated.tray_list, Some(Some(320)));
        assert_eq!(updated.labelled_icons, Some(Some(170)));
        let (_, defaults) = resolve(&config, &BTreeMap::new(), data.path());
        assert_eq!(defaults.labelled_icons, Some(Some(160)));
        assert_eq!(defaults.tray_list, Some(Some(600)));
        let (_, off) = resolve(
            &BTreeMap::from([("tray-list@wisp".into(), false)]),
            &BTreeMap::new(),
            data.path(),
        );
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
    fn mailbox_keeps_attention_across_view_updates_and_clears_it_on_disconnect() {
        let mailbox = Mailbox::new(HWND::default());
        let view = |number| {
            let mut buttons = wisp_plugin_api::Buttons::default();
            buttons.push(wisp_plugin_api::Button::default()).unwrap();
            let body = DockView::new(
                wisp_plugin_api::Text::new("A view").unwrap(),
                buttons,
                wisp_plugin_api::Menu::default(),
            )
            .unwrap();
            Update::View(
                Revision {
                    generation: 1,
                    number: wisp_plugin_api::Number::new(number).unwrap(),
                },
                Some(body),
            )
        };
        mailbox.publish(view(1));
        mailbox.attention(true);
        mailbox.publish(view(2));
        let (update, attention) = mailbox.take_updates();
        assert!(matches!(update, Some(Update::View(revision, Some(_))) if revision.number.get() == 2));
        assert_eq!(attention, Some(true));
        mailbox.publish(Update::Clear);
        mailbox.publish(view(3));
        assert_eq!(mailbox.take_updates().1, Some(false));
    }

    #[test]
    fn mailbox_coalesces_and_posts_again_only_after_drain() {
        let mailbox = Mailbox::new(HWND::default());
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

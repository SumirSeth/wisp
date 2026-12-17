//! Store work runs off the Settings thread and wakes the window on completion.
use super::*;
use crate::plugins::store::{self, Channel, Listing};
use std::{
    collections::BTreeSet,
    path::Path,
    result::Result,
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

pub(super) const STORE_DONE: u32 = WM_APP + 32;
pub(super) const CONFIRM_TIMER: usize = 44;
const CONFIRM_FOR: Duration = Duration::from_secs(10);
static PACKAGE_EDIT: Mutex<()> = Mutex::new(());

pub(super) struct Offer<'a> {
    pub id: PluginId,
    pub name: &'a str,
    pub description: &'a str,
    pub author: &'a str,
    pub channel: Channel,
    pub compatible: bool,
    pub homepage: Option<&'a str>,
}

impl<'a> From<&'a Listing> for Offer<'a> {
    fn from(listing: &'a Listing) -> Self {
        Self {
            id: listing.id,
            name: &listing.name,
            description: &listing.description,
            author: &listing.author,
            channel: listing.channel,
            compatible: listing.compatible(),
            homepage: listing.homepage.as_deref(),
        }
    }
}

// Listings keep their download metadata private. Preview and test fixtures
// supply the same display fields without constructing download metadata.
pub(super) enum Index {
    Live(Vec<Listing>),
    #[cfg(any(debug_assertions, test))]
    Fixture(Vec<Offer<'static>>),
}

impl Index {
    pub fn search(&self, query: &str) -> Vec<Offer<'_>> {
        match self {
            Self::Live(listings) => store::search(listings, query).into_iter().map(Offer::from).collect(),
            #[cfg(any(debug_assertions, test))]
            Self::Fixture(listings) => {
                let query = query.to_lowercase();
                listings
                    .iter()
                    .filter(|row| {
                        [row.name, row.id.as_str(), row.description, row.author]
                            .iter()
                            .any(|value| value.to_lowercase().contains(&query))
                    })
                    .map(|row| Offer { ..*row })
                    .collect()
            }
        }
    }

    fn package(&self, id: PluginId) -> Option<Listing> {
        match self {
            Self::Live(listings) => listings.iter().find(|row| row.id == id).cloned(),
            #[cfg(any(debug_assertions, test))]
            Self::Fixture(_) => None,
        }
    }
}

type Install = fn(PluginId, Option<Listing>, &Path) -> Result<(), String>;

pub(super) struct Backend {
    pub fetch: fn() -> Result<Index, String>,
    pub install: Install,
    pub uninstall: fn(PluginId, &Path) -> Result<(), String>,
}

impl Default for Backend {
    fn default() -> Self {
        Self {
            fetch: || store::fetch().map(Index::Live),
            install: |_, listing, data| store::install(&listing.ok_or("Plugin listing unavailable.")?, data),
            uninstall: store::uninstall,
        }
    }
}

pub(super) enum Browse {
    Idle,
    Loading,
    Ready(Index),
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Install,
    Remove,
}

#[derive(Clone, Copy)]
pub(super) struct Confirmation {
    pub id: PluginId,
    pub action: Action,
    pub deadline: Instant,
}

enum Event {
    Fetched(u64, Result<Index, String>),
    Scanned(BTreeMap<String, InstalledPackage>),
    Edited {
        id: PluginId,
        action: Action,
        package: Option<InstalledPackage>,
        config_changed: bool,
        result: Result<(), String>,
        cleanup_pending: bool,
    },
}

pub(super) struct PluginStore {
    pub backend: Backend,
    pub browse: Browse,
    pub confirmation: Option<Confirmation>,
    pub editing: Option<(PluginId, Action)>,
    pub errors: BTreeMap<PluginId, String>,
    cleanup_pending: BTreeSet<PluginId>,
    fetch_generation: u64,
    scanning: bool,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
}

impl PluginStore {
    pub fn new(preview: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut state = Self {
            backend: Backend::default(),
            browse: Browse::Idle,
            confirmation: None,
            editing: None,
            errors: BTreeMap::new(),
            cleanup_pending: BTreeSet::new(),
            fetch_generation: 0,
            scanning: false,
            tx,
            rx,
        };
        if preview {
            state.backend = preview_backend();
        }
        state
    }

    pub fn ready(&self) -> Option<&Index> {
        match &self.browse {
            Browse::Ready(index) => Some(index),
            _ => None,
        }
    }

    fn work(&self, hwnd: HWND, job: impl FnOnce() -> Event + Send + 'static) {
        let tx = self.tx.clone();
        let hwnd = hwnd.0 as usize;
        std::thread::spawn(move || {
            if tx.send(job()).is_ok() && hwnd != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as _)), STORE_DONE, WPARAM(0), LPARAM(0));
                }
            }
        });
    }
}

impl Settings {
    pub(super) fn ensure_plugin_store(&mut self) {
        if self.welcome.is_some() || (self.page != PLUGINS && self.filter.text().trim().is_empty()) {
            return;
        }
        if self.installed_plugins.is_none() && !self.plugin_store.scanning && self.plugin_store.editing.is_none() {
            let data = self.plugins_data().to_owned();
            self.plugin_store.scanning = true;
            self.plugin_store.work(self.hwnd, move || {
                let _guard = PACKAGE_EDIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                Event::Scanned(plugins::installed(&data))
            });
        }
        if matches!(self.plugin_store.browse, Browse::Idle) {
            self.fetch_plugins();
        }
    }

    pub(super) fn enter_plugins(&mut self) {
        if self.plugin_store.editing.is_none() && self.plugin_store.cleanup_pending.is_empty() {
            self.installed_plugins = None;
        }
        self.fetch_plugins();
    }

    fn fetch_plugins(&mut self) {
        let state = &mut self.plugin_store;
        state.fetch_generation += 1;
        let generation = state.fetch_generation;
        let fetch = state.backend.fetch;
        state.browse = Browse::Loading;
        state.work(self.hwnd, move || {
            let result = std::panic::catch_unwind(fetch).unwrap_or_else(|_| Err("Couldn't load plugins.".into()));
            Event::Fetched(generation, result)
        });
    }

    pub(super) fn plugin_store_done(&mut self) -> bool {
        let mut changed = false;
        while let Ok(event) = self.plugin_store.rx.try_recv() {
            match event {
                Event::Fetched(generation, result) => {
                    if self.plugin_store.fetch_generation != generation {
                        continue;
                    }
                    self.plugin_store.browse = match result {
                        Ok(index) => Browse::Ready(index),
                        Err(_) => Browse::Failed,
                    };
                }
                Event::Scanned(packages) => {
                    self.plugin_store.scanning = false;
                    self.installed_plugins = Some(packages);
                }
                Event::Edited {
                    id,
                    action,
                    package,
                    config_changed,
                    result,
                    cleanup_pending,
                } => {
                    self.plugin_store.editing = None;
                    if cleanup_pending {
                        self.plugin_store.cleanup_pending.insert(id);
                    } else {
                        self.plugin_store.cleanup_pending.remove(&id);
                    }
                    let install_ok = result.is_ok();
                    if config_changed {
                        match action {
                            Action::Install => {
                                self.config.plugins.insert(id.as_str().into(), install_ok);
                            }
                            Action::Remove => {
                                self.config.plugins.remove(id.as_str());
                            }
                        }
                    }
                    if let Some(package) = package {
                        self.installed_plugins
                            .get_or_insert_default()
                            .insert(id.as_str().into(), package);
                    }
                    match result {
                        Ok(()) if action == Action::Remove => {
                            self.installed_plugins.get_or_insert_default().remove(id.as_str());
                        }
                        Err(error) => {
                            self.plugin_store.errors.insert(id, error);
                        }
                        Ok(()) => {}
                    }
                }
            }
            changed = true;
        }
        if changed {
            self.hover = None;
            self.pressed = None;
            self.rebuild();
        }
        changed
    }

    pub(super) fn plugin_store_action(&mut self, control: &str) -> bool {
        if control == "store-retry" {
            self.fetch_plugins();
            self.rebuild();
            return true;
        }
        let Some((action, id)) = control.split_once(':') else {
            return false;
        };
        let Some(id) = PluginId::parse(id) else { return false };
        match action {
            "store-remove" => self.ask_plugin(id, Action::Remove),
            "store-install" => {
                if let Some(row) = self.plugin_offer(id).filter(|row| row.compatible) {
                    if row.channel == Channel::Unofficial {
                        self.ask_plugin(id, Action::Install);
                    } else {
                        self.edit_plugin(id, Action::Install);
                    }
                }
            }
            "store-confirm" => {
                if let Some(prompt) = self.plugin_store.confirmation.filter(|prompt| prompt.id == id) {
                    self.cancel_plugin_prompt(false);
                    if prompt.deadline > Instant::now() {
                        self.edit_plugin(id, prompt.action);
                    } else {
                        self.rebuild();
                    }
                }
            }
            "store-cancel" => self.cancel_plugin_prompt(true),
            "store-homepage" | "installed-homepage" => {
                if let Some(url) = self.plugin_offer(id).and_then(|row| row.homepage)
                    && let Err(error) = system::open_link(self.hwnd, url)
                {
                    self.plugin_store.errors.insert(id, error);
                    self.rebuild();
                }
            }
            _ => return false,
        }
        true
    }

    fn plugin_offer(&self, id: PluginId) -> Option<Offer<'_>> {
        self.plugin_store
            .ready()?
            .search(id.as_str())
            .into_iter()
            .find(|row| row.id == id)
    }

    fn ask_plugin(&mut self, id: PluginId, action: Action) {
        if self.plugin_store.editing.is_some() {
            return;
        }
        self.plugin_store.confirmation = Some(Confirmation {
            id,
            action,
            deadline: Instant::now() + CONFIRM_FOR,
        });
        if !self.hwnd.is_invalid() {
            unsafe {
                SetTimer(Some(self.hwnd), CONFIRM_TIMER, CONFIRM_FOR.as_millis() as u32, None);
            }
        }
        self.rebuild();
        self.focus_plugin_action("store-confirm", id);
    }

    pub(super) fn expire_plugin_prompt(&mut self, now: Instant) -> bool {
        if self
            .plugin_store
            .confirmation
            .is_some_and(|prompt| prompt.deadline <= now)
        {
            self.cancel_plugin_prompt(true);
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_plugin_prompt(&mut self, restore_focus: bool) {
        let Some(prompt) = self.plugin_store.confirmation.take() else {
            return;
        };
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), CONFIRM_TIMER);
            }
        }
        if restore_focus {
            let held_focus = self
                .focus
                .and_then(|i| self.controls.get(i))
                .is_some_and(|c| c.id.starts_with("store-confirm:") || c.id.starts_with("store-cancel:"));
            self.rebuild();
            if held_focus {
                let action = match prompt.action {
                    Action::Install => "store-install",
                    Action::Remove => "store-remove",
                };
                self.focus_plugin_action(action, prompt.id);
            }
        }
    }

    fn focus_plugin_action(&mut self, action: &str, id: PluginId) {
        let control = format!("{action}:{}", id.as_str());
        if let Some(i) = self.controls.iter().position(|c| c.id == control && c.focusable()) {
            self.focus_to(Some(i));
        }
    }

    fn edit_plugin(&mut self, id: PluginId, action: Action) {
        let Some(packages) = &self.installed_plugins else {
            return;
        };
        if self.plugin_store.editing.is_some() || (action == Action::Install && packages.contains_key(id.as_str())) {
            return;
        }
        self.cancel_plugin_prompt(false);
        let state = &mut self.plugin_store;
        let retry_cleanup = state.cleanup_pending.contains(&id);
        let install = state.backend.install;
        let uninstall = state.backend.uninstall;
        let listing = state.ready().and_then(|index| index.package(id));
        let config = Store::new(self.store.path.clone());
        let data = self.plugins_data().to_owned();
        let preview = self.preview;
        self.plugin_store.editing = Some((id, action));
        self.plugin_store.errors.remove(&id);
        self.plugin_store.work(self.hwnd, move || {
            let _guard = PACKAGE_EDIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut config_changed = false;
            let mut package = None;
            let mut cleanup_pending = retry_cleanup;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match action {
                    Action::Install => {
                        // A missing package may still have an enabled key from an older install.
                        config_changed = config.disable_plugin_if_enabled(id.as_str())?;
                        install(id, listing, &data)?;
                        package = plugins::installed(&data).remove(id.as_str());
                        config.set_plugin(id.as_str(), true)?;
                        config_changed = true;
                    }
                    Action::Remove => {
                        if !retry_cleanup {
                            uninstall(id, &data)?;
                        }
                        cleanup_pending = true;
                        config.remove_plugin(id.as_str())?;
                        config_changed = true;
                        cleanup_pending = false;
                    }
                }
                Ok(())
            }))
            .unwrap_or_else(|_| Err("Plugin store unavailable.".into()));
            if config_changed && !preview {
                system::notify_launcher();
            }
            Event::Edited {
                id,
                action,
                package,
                config_changed,
                result,
                cleanup_pending,
            }
        });
        self.hover = None;
        self.pressed = None;
        self.rebuild();
    }
}

fn preview_backend() -> Backend {
    #[cfg(debug_assertions)]
    match std::env::var("WISP_PLUGIN_STORE_FIXTURE").as_deref() {
        Ok("ready") => {
            return Backend {
                fetch: fixture_index,
                install: |_, _, _| {
                    std::thread::sleep(Duration::from_secs(12));
                    Err("Capture finished.".into())
                },
                uninstall: |_, _| Err("Capture fixture.".into()),
            };
        }
        Ok("failed") => {
            return Backend {
                fetch: || Err("Couldn't load plugins.".into()),
                ..Default::default()
            };
        }
        _ => {}
    }
    Backend::default()
}

#[cfg(any(debug_assertions, test))]
pub(super) fn fixture_index() -> Result<Index, String> {
    let offer = |id, name, description, author, channel, compatible, homepage| Offer {
        id: PluginId::parse(id).unwrap(),
        name,
        description,
        author,
        channel,
        compatible,
        homepage,
    };
    Ok(Index::Fixture(vec![
        offer(
            "media@wisp",
            "Media",
            "What's playing, with controls in the dock.",
            "Wisp",
            Channel::Official,
            true,
            Some("https://example.invalid/media"),
        ),
        offer(
            "focus@wisp",
            "Focus timer",
            "Start a focus session from the dock.",
            "Wisp",
            Channel::Official,
            true,
            None,
        ),
        offer(
            "workspace@wisp",
            "Workspace",
            "See your active desktop at a glance.",
            "Wisp",
            Channel::Official,
            false,
            None,
        ),
        offer(
            "weather@northwind",
            "Weather",
            "See the forecast without leaving the dock.",
            "Northwind",
            Channel::Unofficial,
            true,
            Some("https://example.invalid/weather"),
        ),
    ]))
}

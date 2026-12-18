//! Store work runs off the Settings thread and wakes the window on completion.
use super::*;
use crate::{
    indexer::IconPixels,
    plugins::store::{self, Channel, IconSource, Listing},
};
use controls::PluginImage;
use std::{
    collections::{BTreeSet, VecDeque},
    path::Path,
    result::Result,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

pub(super) const STORE_DONE: u32 = WM_APP + 32;
pub(super) const CONFIRM_TIMER: usize = 44;
const CONFIRM_FOR: Duration = Duration::from_secs(10);
static PACKAGE_EDIT: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
pub(super) struct Offer<'a> {
    pub id: PluginId,
    pub name: &'a str,
    pub description: &'a str,
    pub author: &'a str,
    pub version: &'a str,
    pub channel: Channel,
    pub compatible: bool,
    pub homepage: Option<&'a str>,
    pub icon: Option<&'a IconSource>,
}

impl<'a> From<&'a Listing> for Offer<'a> {
    fn from(listing: &'a Listing) -> Self {
        Self {
            id: listing.id,
            name: &listing.name,
            description: &listing.description,
            author: &listing.author,
            version: &listing.version,
            channel: listing.channel,
            compatible: listing.compatible(),
            homepage: listing.homepage.as_deref(),
            icon: listing.icon.as_ref(),
        }
    }
}

// Listings keep their download metadata private. Preview and test fixtures
// supply the same display fields without constructing download metadata.
#[derive(Clone)]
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
                    .copied()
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

    fn offer(&self, id: PluginId) -> Option<Offer<'_>> {
        match self {
            Self::Live(listings) => listings.iter().find(|row| row.id == id).map(Offer::from),
            #[cfg(any(debug_assertions, test))]
            Self::Fixture(listings) => listings.iter().find(|row| row.id == id).copied(),
        }
    }
}

type EditPackage = fn(PluginId, Option<Listing>, &Path) -> Result<(), String>;

pub(super) struct Backend {
    pub fetch: fn() -> Result<Index, String>,
    pub icon: fn(&IconSource, &Path) -> Option<IconPixels>,
    pub install: EditPackage,
    pub update: EditPackage,
    pub outdated: fn(PluginId, Option<&Listing>, &Path) -> Result<bool, String>,
    pub uninstall: fn(PluginId, &Path) -> Result<(), String>,
}

impl Default for Backend {
    fn default() -> Self {
        Self {
            fetch: || store::fetch().map(Index::Live),
            icon: store::fetch_icon,
            install: |_, listing, data| store::install(&listing.ok_or("Plugin listing unavailable.")?, data),
            update: |_, listing, data| store::update(&listing.ok_or("Plugin listing unavailable.")?, data),
            outdated: |_, listing, data| listing.map_or(Ok(false), |listing| store::outdated(listing, data)),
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
    Update,
    Remove,
}

#[derive(Clone, Copy)]
pub(super) struct Confirmation {
    pub id: PluginId,
    pub action: Action,
    pub deadline: Instant,
    pub in_browse: bool,
}

enum Event {
    Fetched(u64, Result<Index, String>),
    IconFetched(IconSource, Option<IconPixels>),
    Scanned(BTreeMap<String, InstalledPackage>),
    UpdatesChecked(u64, BTreeMap<PluginId, String>),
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
    pub updates: BTreeMap<PluginId, String>,
    pub checking_updates: bool,
    pub icons: BTreeMap<[u8; 32], Arc<IconPixels>>,
    failed_icons: BTreeSet<IconSource>,
    fetching_icon: bool,
    update_generation: u64,
    update_queue: VecDeque<PluginId>,
    approved_updates: BTreeSet<PluginId>,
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
            updates: BTreeMap::new(),
            checking_updates: false,
            icons: BTreeMap::new(),
            failed_icons: BTreeSet::new(),
            fetching_icon: false,
            update_generation: 0,
            update_queue: VecDeque::new(),
            approved_updates: BTreeSet::new(),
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
    pub(super) fn fetch_visible_plugin_icon(&mut self) {
        let state = &self.plugin_store;
        if state.fetching_icon {
            return;
        }
        let source = self.controls.iter().find_map(|row| {
            let Some(PluginImage::Store(source)) = row.plugin_tile.as_ref().and_then(|tile| tile.image.as_ref()) else {
                return None;
            };
            (row.rect.bottom > self.scroll + controls::HEADER
                && row.rect.top < self.scroll + self.height
                && !state.icons.contains_key(&source.sha256)
                && !state.failed_icons.contains(source))
            .then(|| source.clone())
        });
        let Some(source) = source else { return };
        let data = self.plugins_data().to_owned();
        let state = &mut self.plugin_store;
        let fetch = state.backend.icon;
        state.fetching_icon = true;
        state.work(self.hwnd, move || {
            let pixels = std::panic::catch_unwind(|| fetch(&source, &data)).ok().flatten();
            Event::IconFetched(source, pixels)
        });
    }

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
        self.plugin_store.approved_updates.clear();
        self.plugin_store.update_queue.clear();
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
        state.icons.clear();
        state.failed_icons.clear();
        state.updates.clear();
        state.update_generation += 1;
        state.checking_updates = false;
        state.work(self.hwnd, move || {
            let result = std::panic::catch_unwind(fetch).unwrap_or_else(|_| Err("Couldn't load plugins.".into()));
            Event::Fetched(generation, result)
        });
    }

    fn check_plugin_updates(&mut self) {
        let data = self.plugins_data().to_owned();
        let state = &mut self.plugin_store;
        let (Some(index), Some(packages)) = (state.ready().cloned(), &self.installed_plugins) else {
            return;
        };
        let ids: BTreeSet<_> = packages.keys().filter_map(|id| PluginId::parse(id)).collect();
        state.update_generation += 1;
        let generation = state.update_generation;
        let outdated = state.backend.outdated;
        state.checking_updates = true;
        state.work(self.hwnd, move || {
            let _guard = PACKAGE_EDIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut updates = BTreeMap::new();
            for row in index.search("") {
                if !row.compatible || !ids.contains(&row.id) {
                    continue;
                }
                let listing = index.package(row.id);
                match outdated(row.id, listing.as_ref(), &data) {
                    Ok(true) => {
                        updates.insert(row.id, row.version.to_owned());
                    }
                    Ok(false) => {}
                    Err(error) => eprintln!("Could not check {} for updates: {error}", row.id.as_str()),
                }
            }
            Event::UpdatesChecked(generation, updates)
        });
    }

    pub(super) fn plugin_store_done(&mut self) -> bool {
        let mut changed = false;
        let mut icon_changed = false;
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
                    self.check_plugin_updates();
                }
                Event::IconFetched(source, pixels) => {
                    self.plugin_store.fetching_icon = false;
                    if let Some(pixels) = pixels {
                        self.plugin_store.icons.insert(source.sha256, Arc::new(pixels));
                    } else {
                        self.plugin_store.failed_icons.insert(source);
                    }
                    icon_changed = true;
                    continue;
                }
                Event::Scanned(packages) => {
                    self.plugin_store.scanning = false;
                    self.installed_plugins = Some(packages);
                    self.check_plugin_updates();
                }
                Event::UpdatesChecked(generation, updates) => {
                    if self.plugin_store.update_generation != generation {
                        continue;
                    }
                    self.plugin_store.checking_updates = false;
                    self.plugin_store.updates = updates;
                    self.next_plugin_update();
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
                    let edit_ok = result.is_ok();
                    if config_changed {
                        match action {
                            Action::Install => {
                                self.config.plugins.insert(id.as_str().into(), edit_ok);
                            }
                            Action::Remove => {
                                self.config.plugins.remove(id.as_str());
                            }
                            Action::Update => {}
                        }
                    }
                    if let Some(package) = package {
                        self.installed_plugins
                            .get_or_insert_default()
                            .insert(id.as_str().into(), package);
                    }
                    if edit_ok && matches!(action, Action::Remove | Action::Update) {
                        self.plugin_store.updates.remove(&id);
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
                    self.check_plugin_updates();
                }
            }
            changed = true;
        }
        if changed {
            self.hover = None;
            self.pressed = None;
            self.rebuild();
        }
        changed || icon_changed
    }

    pub(super) fn plugin_store_action(&mut self, control: &str) -> bool {
        if control == "store-retry" {
            self.fetch_plugins();
            self.rebuild();
            return true;
        }
        if control == "store-update-all" {
            if self.plugin_store.editing.is_none() && self.plugin_store.confirmation.is_none() {
                self.plugin_store.update_queue = self.plugin_store.updates.keys().copied().collect();
                self.next_plugin_update();
            }
            return true;
        }
        let Some((action, id)) = control.split_once(':') else {
            return false;
        };
        let Some(id) = PluginId::parse(id) else { return false };
        match action {
            "store-remove" => self.ask_plugin(id, Action::Remove, false),
            "store-install" => {
                if let Some(row) = self.plugin_offer(id).filter(|row| row.compatible) {
                    if row.channel == Channel::Unofficial {
                        self.ask_plugin(id, Action::Install, true);
                    } else {
                        self.edit_plugin(id, Action::Install);
                    }
                }
            }
            "store-update" | "browse-update" => self.request_plugin_update(id, action == "browse-update"),
            "store-confirm" => {
                if let Some(prompt) = self.plugin_store.confirmation.filter(|prompt| prompt.id == id) {
                    self.cancel_plugin_prompt(false);
                    if prompt.deadline > Instant::now() {
                        if prompt.action == Action::Update {
                            self.plugin_store.approved_updates.insert(id);
                        }
                        self.edit_plugin(id, prompt.action);
                    } else {
                        self.next_plugin_update();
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

    fn next_plugin_update(&mut self) {
        if self.plugin_store.editing.is_some() || self.plugin_store.confirmation.is_some() {
            return;
        }
        while let Some(id) = self.plugin_store.update_queue.pop_front() {
            if self.plugin_store.updates.contains_key(&id) {
                self.request_plugin_update(id, false);
                break;
            }
        }
    }

    fn request_plugin_update(&mut self, id: PluginId, in_browse: bool) {
        if !self.plugin_store.updates.contains_key(&id) {
            return;
        }
        if self
            .plugin_offer(id)
            .is_some_and(|row| row.channel == Channel::Unofficial)
            && !self.plugin_store.approved_updates.contains(&id)
        {
            self.ask_plugin(id, Action::Update, in_browse);
        } else {
            self.edit_plugin(id, Action::Update);
        }
    }

    pub(super) fn plugin_offer(&self, id: PluginId) -> Option<Offer<'_>> {
        self.plugin_store.ready()?.offer(id)
    }

    fn ask_plugin(&mut self, id: PluginId, action: Action, in_browse: bool) {
        if self.plugin_store.editing.is_some() {
            return;
        }
        self.plugin_store.confirmation = Some(Confirmation {
            id,
            action,
            deadline: Instant::now() + CONFIRM_FOR,
            in_browse,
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
                    Action::Update if prompt.in_browse => "browse-update",
                    Action::Update => "store-update",
                };
                self.focus_plugin_action(action, prompt.id);
            }
            self.next_plugin_update();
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
        let edit = match action {
            Action::Install | Action::Remove => state.backend.install,
            Action::Update => state.backend.update,
        };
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
                        edit(id, listing, &data)?;
                        package = plugins::installed(&data).remove(id.as_str());
                        config.set_plugin(id.as_str(), true)?;
                        config_changed = true;
                    }
                    Action::Update => {
                        edit(id, listing, &data)?;
                        package = plugins::installed(&data).remove(id.as_str());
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
            if !preview {
                if action == Action::Update {
                    system::notify_plugin_packages_changed();
                } else if config_changed {
                    system::notify_launcher();
                }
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
        Ok("icons") => {
            const PNG: &[u8] = include_bytes!("../../tests/fixtures/plugins/media-icon.png");
            static SOURCE: std::sync::LazyLock<IconSource> = std::sync::LazyLock::new(|| IconSource {
                url: "https://example.invalid/media.png".into(),
                sha256: crate::download::sha256(PNG),
            });
            return Backend {
                fetch: || {
                    let mut index = fixture_index()?;
                    if let Index::Fixture(offers) = &mut index {
                        offers[0].icon = Some(&SOURCE);
                    }
                    Ok(index)
                },
                icon: |source, data| store::fetch_icon_with(source, data, |_, _| Ok(PNG.to_vec())),
                ..Default::default()
            };
        }
        Ok("updates") => {
            return Backend {
                fetch: fixture_index,
                outdated: |id, _, data| Ok(data.join("plugins").join(id.as_str()).join("old.dat").is_file()),
                update: |_, _, _| {
                    std::thread::sleep(Duration::from_secs(12));
                    Err("Capture finished.".into())
                },
                ..Default::default()
            };
        }
        Ok("ready") => {
            return Backend {
                fetch: fixture_index,
                install: |_, _, _| {
                    std::thread::sleep(Duration::from_secs(12));
                    Err("Capture finished.".into())
                },
                uninstall: |_, _| Err("Capture fixture.".into()),
                ..Default::default()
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
        version: "0.1.1",
        channel,
        compatible,
        homepage,
        icon: None,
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
            "color-picker@wisp",
            "Color Picker",
            "Pick a color from the dock.",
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

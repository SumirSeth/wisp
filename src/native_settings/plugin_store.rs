//! Store work runs off the Settings thread and wakes the window on completion.
use super::*;
use crate::{
    indexer::IconPixels,
    plugins::store::{self, Channel, IconSource, ImageKind, Listing},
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
/// A dropped connection is common enough to try a picture again.
const ART_TRIES: u32 = 4;
const ART_RETRY_AFTER: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1500 });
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
    pub preview: Option<&'a IconSource>,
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
            preview: listing.preview.as_ref(),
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

    pub fn offer(&self, id: PluginId) -> Option<Offer<'_>> {
        match self {
            Self::Live(listings) => listings.iter().find(|row| row.id == id).map(Offer::from),
            #[cfg(any(debug_assertions, test))]
            Self::Fixture(listings) => listings.iter().find(|row| row.id == id).copied(),
        }
    }
}

type EditPackage = fn(PluginId, Option<Listing>, &Path) -> Result<(), String>;

pub(super) struct Backend {
    pub fetch: fn(&Path) -> Result<Index, String>,
    pub icon: fn(&IconSource, &Path) -> Option<IconPixels>,
    pub preview: fn(&IconSource, &Path) -> Option<IconPixels>,
    pub install: EditPackage,
    pub update: EditPackage,
    pub outdated: fn(PluginId, Option<&Listing>, &Path) -> Result<bool, String>,
    pub uninstall: fn(PluginId, &Path) -> Result<(), String>,
}

impl Default for Backend {
    fn default() -> Self {
        Self {
            fetch: |data| store::fetch(data).map(Index::Live),
            icon: store::fetch_icon,
            preview: store::fetch_preview,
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
    ArtFetched(u64, ImageKind, IconSource, Option<IconPixels>),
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
    pub pictures: BTreeMap<[u8; 32], Arc<IconPixels>>,
    /// How often each picture failed to load.
    failed_art: BTreeMap<(ImageKind, IconSource), u32>,
    fetching_art: bool,
    update_generation: u64,
    update_queue: VecDeque<PluginId>,
    approved_updates: BTreeSet<PluginId>,
    cleanup_pending: BTreeSet<PluginId>,
    enable_pending: BTreeSet<PluginId>,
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
            pictures: BTreeMap::new(),
            failed_art: BTreeMap::new(),
            fetching_art: false,
            update_generation: 0,
            update_queue: VecDeque::new(),
            approved_updates: BTreeSet::new(),
            cleanup_pending: BTreeSet::new(),
            enable_pending: BTreeSet::new(),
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
    pub(super) fn fetch_visible_plugin_art(&mut self) {
        const LIVE_PICTURES: usize = 16;
        let top = self.scroll + self.content_top();
        let bottom = self.scroll + self.height;
        let visible = |row: &&Control| row.rect.bottom > top && row.rect.top < bottom;
        let pictures: Vec<_> = self
            .controls
            .iter()
            .filter_map(|row| {
                let source = row.picture_source()?;
                let height = if matches!(row.kind, Kind::PluginPicture(_)) {
                    row.rect.bottom - row.rect.top
                } else {
                    plugins_page::picture_height(row.rect)
                };
                (row.rect.top + height > top && row.rect.top < bottom).then_some(source)
            })
            .take(LIVE_PICTURES)
            .collect();
        let state = &mut self.plugin_store;
        state
            .pictures
            .retain(|hash, _| pictures.iter().any(|source| &source.sha256 == hash));
        if state.fetching_art {
            return;
        }
        let icons = self.controls.iter().filter(visible).filter_map(|row| {
            match row.plugin_tile.as_ref().and_then(|tile| tile.image.as_ref()) {
                Some(PluginImage::Store(source)) => Some((ImageKind::Icon, source, state.backend.icon)),
                _ => None,
            }
        });
        let pictures = pictures
            .into_iter()
            .map(|source| (ImageKind::Preview, source, state.backend.preview));
        // One that failed waits behind the ones not tried yet.
        let job = icons
            .chain(pictures)
            .filter(|(kind, source, _)| {
                let loaded = match kind {
                    ImageKind::Icon => &state.icons,
                    ImageKind::Preview => &state.pictures,
                };
                !loaded.contains_key(&source.sha256)
            })
            .map(|(kind, source, fetch)| {
                let failed = state.failed_art.get(&(kind, source.clone())).copied().unwrap_or(0);
                (failed, kind, source, fetch)
            })
            .filter(|(failed, ..)| *failed < ART_TRIES)
            .min_by_key(|(failed, ..)| *failed);
        let Some((failed, kind, source, fetch)) = job else {
            return;
        };
        let source = source.clone();
        let generation = state.fetch_generation;
        let data = self.store.path.parent().unwrap_or_else(|| Path::new(".")).to_owned();
        state.fetching_art = true;
        state.work(self.hwnd, move || {
            std::thread::sleep(ART_RETRY_AFTER * failed);
            let pixels = std::panic::catch_unwind(|| fetch(&source, &data)).ok().flatten();
            Event::ArtFetched(generation, kind, source, pixels)
        });
    }

    pub(super) fn ensure_plugin_store(&mut self) {
        if self.welcome.is_some()
            || (!self.tour_shows_plugins() && self.page != PLUGINS && self.filter.text().trim().is_empty())
        {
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

    pub(super) fn fetch_plugins(&mut self) {
        let data = self.plugins_data().to_owned();
        let state = &mut self.plugin_store;
        state.fetch_generation += 1;
        let generation = state.fetch_generation;
        let fetch = state.backend.fetch;
        state.browse = Browse::Loading;
        state.icons.clear();
        state.pictures.clear();
        state.failed_art.clear();
        state.updates.clear();
        state.update_generation += 1;
        state.checking_updates = false;
        state.work(self.hwnd, move || {
            let result =
                std::panic::catch_unwind(|| fetch(&data)).unwrap_or_else(|_| Err("Couldn't load plugins.".into()));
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
                Event::ArtFetched(generation, kind, source, pixels) => {
                    self.plugin_store.fetching_art = false;
                    if generation == self.plugin_store.fetch_generation {
                        if let Some(pixels) = pixels {
                            let cache = match kind {
                                ImageKind::Icon => &mut self.plugin_store.icons,
                                ImageKind::Preview => &mut self.plugin_store.pictures,
                            };
                            cache.insert(source.sha256, Arc::new(pixels));
                        } else {
                            *self.plugin_store.failed_art.entry((kind, source)).or_default() += 1;
                        }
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
                    if action == Action::Install && package.is_some() && !edit_ok {
                        self.plugin_store.enable_pending.insert(id);
                    } else if edit_ok {
                        self.plugin_store.enable_pending.remove(&id);
                    }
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
                    self.tour_install_done(id, action, edit_ok);
                    self.check_plugin_updates();
                }
            }
            changed = true;
        }
        if changed {
            self.next_tour_install();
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

    pub(super) fn edit_plugin(&mut self, id: PluginId, action: Action) {
        if self.tour.is_none() {
            self.keep_plugin_tab();
        }
        let Some(packages) = &self.installed_plugins else {
            return;
        };
        let enable_only = packages.contains_key(id.as_str()) && self.plugin_store.enable_pending.contains(&id);
        if self.plugin_store.editing.is_some()
            || (action == Action::Install && packages.contains_key(id.as_str()) && !enable_only)
        {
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
                        if !enable_only {
                            // A missing package may still have an enabled key from an older install.
                            config_changed = config.disable_plugin_if_enabled(id.as_str())?;
                            edit(id, listing, &data)?;
                            package = plugins::installed(&data).remove(id.as_str());
                        }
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
    {
        let preset = std::env::var("WISP_PLUGIN_STORE_FIXTURE").unwrap_or_default();
        let mut backend = Backend {
            icon: |source, data| fixture_art(ImageKind::Icon, source, data),
            preview: |source, data| fixture_art(ImageKind::Preview, source, data),
            install: |_, _, _| fixture_edit("Download failed."),
            update: |_, _, _| fixture_edit("Update download failed."),
            uninstall: |_, _| fixture_edit("Package is in use."),
            ..Backend::default()
        };
        backend.fetch = match preset.as_str() {
            "icons" => |_| catalog_fixture(false),
            "ready" | "updates" | "update" | "whats-new" | "whats-new-failed" => |_| catalog_fixture(true),
            "failed" => |_| Err("Couldn't load plugins.".into()),
            "loading" => |_| {
                std::thread::sleep(Duration::from_secs(8));
                catalog_fixture(true)
            },
            _ => return Backend::default(),
        };
        match preset.as_str() {
            "whats-new" => backend.install = fixture_install,
            "whats-new-failed" => {
                backend.install = |id, release, data| match id.as_str() {
                    "focus-timer@wisp" => fixture_edit("Download failed."),
                    _ => fixture_install(id, release, data),
                }
            }
            _ => {}
        }
        backend.outdated = match preset.as_str() {
            "updates" => |id, _, data| Ok(data.join("plugins").join(id.as_str()).join("old.dat").is_file()),
            "update" => |id, _, _| Ok(id.as_str() == "media@wisp"),
            _ => |_, _, _| Ok(false),
        };
        backend
    }
    #[cfg(not(debug_assertions))]
    Backend::default()
}

#[cfg(debug_assertions)]
fn fixture_edit(error: &str) -> Result<(), String> {
    std::thread::sleep(Duration::from_millis(1700));
    Err(error.into())
}

#[cfg(debug_assertions)]
fn fixture_install(id: PluginId, _: Option<Listing>, data: &Path) -> Result<(), String> {
    std::thread::sleep(Duration::from_millis(1200));
    let Index::Fixture(offers) = catalog_fixture(false)? else {
        unreachable!()
    };
    let offer = offers.iter().find(|offer| offer.id == id).ok_or("Missing fixture")?;
    let dir = data.join("plugins").join(id.as_str());
    let manifest = format!(
        "id = {:?}\nversion = \"0.1.0\"\napi = \"0.1\"\nname = {:?}\nextension = \"dock-apps\"\npresentation = \"labelled\"\n",
        id.as_str(),
        offer.name,
    );
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join("plugin.toml"), manifest))
        .map_err(|error| error.to_string())
}

#[cfg(debug_assertions)]
type FixtureArt = BTreeMap<&'static str, (IconSource, &'static [u8])>;

#[cfg(debug_assertions)]
fn fixture_artwork() -> &'static FixtureArt {
    use std::sync::LazyLock;
    macro_rules! art {
        ($name:literal) => {
            (
                $name,
                include_bytes!(concat!("../../tests/fixtures/plugins/store/", $name, ".png")).as_slice(),
            )
        };
    }
    static ART: LazyLock<FixtureArt> = LazyLock::new(|| {
        [
            art!("media"),
            art!("focus-timer"),
            art!("tray-list"),
            art!("quick-notes"),
            art!("labelled-icons"),
            art!("system-monitor"),
            art!("focus-timer-preview"),
            art!("tray-list-preview"),
            art!("media-preview"),
            art!("system-monitor-preview"),
            art!("quick-notes-preview"),
            art!("labelled-icons-preview"),
        ]
        .into_iter()
        .map(|(name, png)| {
            (
                name,
                (
                    IconSource {
                        url: format!("https://example.invalid/{name}.png"),
                        sha256: crate::download::sha256(png),
                    },
                    png,
                ),
            )
        })
        .collect()
    });
    &ART
}

#[cfg(debug_assertions)]
fn fixture_art(kind: ImageKind, source: &IconSource, data: &Path) -> Option<IconPixels> {
    let (_, png) = fixture_artwork().values().find(|(art, _)| art == source)?;
    store::fetch_image_with(kind, source, data, |_, _| Ok(png.to_vec()))
}

#[cfg(debug_assertions)]
fn catalog_fixture(pictures: bool) -> Result<Index, String> {
    let art = fixture_artwork();
    let offers = [
        (
            "focus-timer@wisp",
            "focus-timer",
            "Focus Timer",
            "Scroll on the clock to start a countdown.",
        ),
        (
            "tray-list@wisp",
            "tray-list",
            "Tray List",
            "Hidden tray icons, with their names.",
        ),
        ("media@wisp", "media", "Media", "See what's playing and control it."),
        (
            "system-monitor@wisp",
            "system-monitor",
            "System Monitor",
            "CPU and memory, live in the dock.",
        ),
        (
            "notes@wisp",
            "quick-notes",
            "Quick Notes",
            "Jot something down from the launcher.",
        ),
        (
            "labelled-icons@wisp",
            "labelled-icons",
            "Labelled Icons",
            "Window titles beside dock icons.",
        ),
    ];
    let mut catalog: Vec<_> = offers
        .into_iter()
        .map(|(id, slug, name, description)| Offer {
            id: PluginId::parse(id).unwrap(),
            name,
            description,
            author: "Wisp",
            version: "0.1.1",
            channel: Channel::Official,
            compatible: true,
            homepage: Some("https://github.com/SumirSeth/wisp-plugins"),
            icon: art.get(slug).map(|(source, _)| source),
            preview: pictures
                .then(|| art.get(format!("{slug}-preview").as_str()))
                .flatten()
                .map(|(source, _)| source),
        })
        .collect();
    let Index::Fixture(extras) = fixture_index()? else {
        unreachable!()
    };
    catalog.extend(
        extras
            .into_iter()
            .filter(|offer| matches!(offer.id.as_str(), "weather@northwind" | "workspace@wisp")),
    );
    Ok(Index::Fixture(catalog))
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
        preview: None,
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

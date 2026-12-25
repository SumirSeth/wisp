mod framing;
pub(crate) mod icon;
mod manifest;
pub(crate) mod secret;
pub(crate) mod settings;
pub(crate) mod shortcuts;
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
pub(crate) use wisp_plugin_api::lifecycle::{Revision, TileRevision};
use wisp_plugin_api::{ClockFace, ClockInput, MAX_NOTICE, MAX_TITLE, Tile, TileIndex};

const KEY_LEN: usize = "plugin:".len() + wisp_plugin_api::MAX_ID + 1 + wisp_plugin_api::MAX_SECTION_ID;

/// The plugin whose card asked for its launcher keyword mode, waiting for
/// the launcher window to pick it up.
static LAUNCHER_REQUEST: std::sync::Mutex<Option<Id>> = std::sync::Mutex::new(None);

pub(crate) fn ask_for_launcher(id: Id) {
    *LAUNCHER_REQUEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
}

pub(crate) fn take_launcher_request() -> Option<Id> {
    LAUNCHER_REQUEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// What the host does for a plugin action it handles itself.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)] // Each variant names what it opens.
pub(crate) enum HostAction {
    OpenNow,
    /// Opens the launcher in the plugin's keyword mode.
    OpenLauncher,
    /// Opens this resolved target: a System32 executable's full path or an
    /// `ms-settings:` URI.
    OpenApp(String),
}

/// The saved dock order key, kept inline for hit testing and dragging.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SectionKey {
    bytes: [u8; KEY_LEN],
    len: u8,
}

impl SectionKey {
    pub(crate) fn new(plugin: Id, section: &str) -> Option<Self> {
        if !wisp_plugin_api::valid_section_id(section) {
            return None;
        }
        let mut bytes = [0; KEY_LEN];
        bytes[..7].copy_from_slice(b"plugin:");
        let split = 7 + plugin.as_str().len();
        bytes[7..split].copy_from_slice(plugin.as_str().as_bytes());
        bytes[split] = b'/';
        let len = split + 1 + section.len();
        bytes[split + 1..len].copy_from_slice(section.as_bytes());
        Some(Self { bytes, len: len as u8 })
    }

    pub(crate) fn parse(key: &str) -> Option<Self> {
        let (plugin, section) = key.strip_prefix("plugin:")?.split_once('/')?;
        Self::new(Id::parse(plugin)?, section)
    }

    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).expect("ASCII dock section key")
    }

    pub(crate) fn plugin(self) -> Id {
        let (plugin, _) = self.as_str()[7..].split_once('/').expect("dock section key");
        Id::parse(plugin).expect("valid plugin ID")
    }
}

impl std::fmt::Debug for SectionKey {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(output)
    }
}

#[derive(Debug)]
pub(crate) struct Bitmap {
    pub side: u32,
    /// Alpha samples for a mask, premultiplied BGRA for a colour icon.
    pub pixels: Box<[u8]>,
    pub mask: bool,
}

impl Bitmap {
    pub(crate) fn bgra(&self, tint: [u8; 3]) -> std::borrow::Cow<'_, [u8]> {
        if self.mask {
            std::borrow::Cow::Owned(
                self.pixels
                    .iter()
                    .flat_map(|&alpha| {
                        let [r, g, b] = tint.map(|channel| ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8);
                        [b, g, r, alpha]
                    })
                    .collect(),
            )
        } else {
            std::borrow::Cow::Borrowed(&self.pixels)
        }
    }

    /// A content hash, so a launcher icon cache key changes with the image.
    pub(crate) fn digest(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ u64::from(self.mask);
        for byte in &self.pixels {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash
    }

    pub(crate) fn icon_pixels(&self, tint: [u8; 3]) -> crate::indexer::IconPixels {
        crate::indexer::IconPixels {
            width: self.side,
            height: self.side,
            bgra: self.bgra(tint).into_owned(),
        }
    }

    fn decode(image: &wisp_plugin_api::IconImage) -> Self {
        let mask = image.format() == wisp_plugin_api::IconFormat::Mask;
        let mut pixels: Box<[u8]> = Box::from(image.pixels());
        if !mask {
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        Self {
            side: image.side() as u32,
            pixels,
            mask,
        }
    }
}

/// Launcher rows from one plugin, in the order they arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LauncherUpdate {
    pub id: wisp_plugin_api::Number,
    /// The companion connection that sent these rows. A restarted companion
    /// answers a replayed query from scratch, so its rows replace older ones.
    pub epoch: u64,
    /// An empty initial batch stays distinguishable when later batches coalesce.
    pub first_has_items: bool,
    pub done: bool,
    pub items: Vec<wisp_plugin_api::LauncherItem>,
}

#[derive(Default)]
struct Changes {
    views: BTreeMap<wisp_plugin_api::Section, (Revision, Option<Box<DockView>>)>,
    attention: BTreeMap<wisp_plugin_api::Section, bool>,
    icons: BTreeMap<u16, std::sync::Arc<Bitmap>>,
    keys: Option<Box<[SectionKey]>>,
    clock: Option<(u64, Option<ClockFace>)>,
    launcher: Option<LauncherUpdate>,
    clear: bool,
    // --- Now tiles and notifications ---
    tiles: BTreeMap<TileIndex, (TileRevision, Option<Tile>)>,
    notices: Vec<Notice>,
}

impl Changes {
    fn pending(&self) -> bool {
        self.clear
            || !self.views.is_empty()
            || !self.attention.is_empty()
            || !self.icons.is_empty()
            || self.keys.is_some()
            || self.clock.is_some()
            || !self.tiles.is_empty()
            || !self.notices.is_empty()
            || self.launcher.is_some()
    }
}

// --- Now tiles and notifications ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    generation: u64,
    pub title: wisp_plugin_api::Text<MAX_TITLE>,
    pub body: wisp_plugin_api::Text<MAX_NOTICE>,
    pub action: Option<u16>,
}

/// A notification from a plugin, ready for the host to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueuedNotice {
    pub generation: u64,
    pub plugin: Id,
    pub name: String,
    pub title: wisp_plugin_api::Text<MAX_TITLE>,
    pub body: wisp_plugin_api::Text<MAX_NOTICE>,
    pub action: Option<u16>,
}

/// A token bucket: a burst of three, then one notification per ten seconds.
#[derive(Debug)]
struct NotifyLimit {
    tokens: f32,
    at: std::time::Instant,
}

impl NotifyLimit {
    const BURST: f32 = 3.0;
    const REFILL: f32 = 10.0;

    fn new(now: std::time::Instant) -> Self {
        Self {
            tokens: Self::BURST,
            at: now,
        }
    }

    fn allow(&mut self, now: std::time::Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f32();
        self.tokens = (self.tokens + elapsed / Self::REFILL).min(Self::BURST);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

impl Default for NotifyLimit {
    fn default() -> Self {
        Self::new(std::time::Instant::now())
    }
}

// --- end Now tiles and notifications ---

use wisp_plugin_api::{Action, DockView};

pub(crate) fn enabled_ids(config: &BTreeMap<String, bool>) -> impl Iterator<Item = Id> {
    config
        .iter()
        .filter_map(|(name, enabled)| enabled.then(|| Id::parse(name)).flatten())
}

/// A plugin's declared shortcuts, read only for a plugin the caller enables.
pub(crate) fn shortcuts(data: &Path, id: Id) -> Result<Vec<shortcuts::Shortcut>, String> {
    manifest::package(data, id).map(|package| package.shortcuts)
}

/// A plugin that can answer launcher queries, read from its manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LauncherPlugin {
    pub id: Id,
    /// The group label shown on its rows.
    pub name: String,
    /// Asked for this word alone or followed by a space.
    pub keyword: Option<String>,
    /// Asked for non-empty queries outside keyword mode.
    pub global: bool,
}

/// Plugins that change how Wisp draws parts it already has. They run no process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Presenters {
    pub tray_list: Option<Option<u16>>,
    /// Labelled dock buttons, with the package's widest button if it set one.
    pub labelled_icons: Option<Option<u16>>,
    /// Plugins that can answer launcher queries.
    pub launcher: Vec<LauncherPlugin>,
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
            Ok(manifest::Contribution::DockSection { .. }) => {
                presenters.launcher.extend(package.launcher);
                continue;
            }
            Err(_) => continue,
        }
        sections.remove(id.as_str());
    }
    (sections, presenters)
}

/// A dock section's parts: its card, if it has one, then its buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slots {
    pub id: SectionKey,
    pub parts: u8,
    pub card: bool,
    pub compact: bool,
    /// The part index of the one button drawing a graph, if any.
    pub graph: Option<u8>,
}

impl Slots {
    pub(crate) fn of(id: SectionKey, body: &DockView) -> Self {
        Self {
            id,
            parts: body.parts() as u8,
            card: body.card.is_some(),
            compact: body
                .card
                .as_ref()
                .is_some_and(|card| card.layout == wisp_plugin_api::CardLayout::Compact),
            graph: body
                .buttons()
                .iter()
                .position(|button| button.graph.is_some())
                .map(|index| (index + usize::from(body.card.is_some())) as u8),
        }
    }
}

pub(crate) struct View {
    pub revision: Revision,
    pub body: DockView,
    /// When this view arrived, for advancing a hover card's timeline.
    pub updated: std::time::Instant,
}

// --- Now tiles ---

pub(crate) struct TileView {
    pub revision: TileRevision,
    pub body: Tile,
}

/// One Now tile from any running plugin, in display order.
#[derive(Clone)]
pub(crate) struct TileEntry {
    pub plugin: Id,
    pub index: TileIndex,
    pub view: Tile,
}

// --- end Now tiles ---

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
    changes: Changes,
    posted: bool,
    closed: bool,
    finished: bool,
    abandoned: bool,
    ready: bool,
    failure: Option<Status>,
    // --- Now tiles and notifications ---
    name: String,
    limit: NotifyLimit,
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
        state.posted = (state.changes.pending() || state.finished) && self.notify();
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
        self.change(
            |state| match value {
                Update::View(revision, body) => {
                    state.ready = true;
                    state.failure = None;
                    if body.is_none() {
                        state.changes.attention.insert(revision.section, false);
                    }
                    state
                        .changes
                        .views
                        .insert(revision.section, (revision, body.map(Box::new)));
                }
                Update::Clear => {
                    // The next connection can publish before the dock drains this.
                    state.changes.clear = true;
                    state.changes.views.clear();
                    state.changes.clock = None;
                    state.changes.attention.clear();
                    state.changes.icons.clear();
                    state.changes.tiles.clear();
                    state.changes.notices.clear();
                    state.changes.launcher = None;
                }
            },
            notify,
        );
    }

    fn change(&self, apply: impl FnOnce(&mut Pending), notify: impl FnOnce() -> bool) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            apply(&mut state);
            if !state.posted && state.changes.pending() {
                state.posted = notify();
            }
        }
    }

    fn attention(&self, section: wisp_plugin_api::Section, active: bool) {
        self.change(
            |state| {
                state.changes.attention.insert(section, active);
            },
            || self.notify(),
        );
    }

    fn icon(&self, id: u16, image: &wisp_plugin_api::IconImage) {
        let bitmap = std::sync::Arc::new(Bitmap::decode(image));
        self.change(
            |state| {
                state.changes.icons.insert(id, bitmap);
            },
            || self.notify(),
        );
    }

    fn launcher(&self, epoch: u64, id: wisp_plugin_api::Number, done: bool, items: &wisp_plugin_api::LauncherItems) {
        self.change(
            |state| match &mut state.changes.launcher {
                Some(update) if update.id == id && update.epoch == epoch => {
                    update.items.extend(items.iter().cloned());
                    update.done |= done;
                }
                current => {
                    *current = Some(LauncherUpdate {
                        id,
                        epoch,
                        first_has_items: !items.is_empty(),
                        done,
                        items: items.to_vec(),
                    });
                }
            },
            || self.notify(),
        );
    }

    fn sections(&self, keys: Box<[SectionKey]>) {
        self.change(|state| state.changes.keys = Some(keys), || self.notify());
    }

    fn clock(&self, generation: u64, face: Option<ClockFace>) {
        self.change(
            |state| {
                state.ready = true;
                state.failure = None;
                state.changes.clock = Some((generation, face));
            },
            || self.notify(),
        );
    }

    // --- Now tiles and notifications ---

    fn set_name(&self, name: &str) {
        self.state.lock().unwrap().name = name.to_owned();
    }

    fn name(&self) -> String {
        self.state.lock().unwrap().name.clone()
    }

    fn tile(&self, revision: TileRevision, view: Option<Tile>) {
        self.change(
            |state| {
                state.ready = true;
                state.failure = None;
                state.changes.tiles.insert(revision.tile, (revision, view));
            },
            || self.notify(),
        );
    }

    fn notice(
        &self,
        generation: u64,
        title: wisp_plugin_api::Text<MAX_TITLE>,
        body: wisp_plugin_api::Text<MAX_NOTICE>,
        action: Option<u16>,
    ) {
        self.change(
            |state| {
                // The rate limit is the real bound; this caps a stalled UI thread.
                if state.changes.notices.len() < 4 && state.limit.allow(std::time::Instant::now()) {
                    state.changes.notices.push(Notice {
                        generation,
                        title,
                        body,
                        action,
                    });
                }
            },
            || self.notify(),
        );
    }

    // --- end Now tiles and notifications ---

    fn take_updates(&self) -> Changes {
        let mut state = self.state.lock().unwrap();
        state.posted = false;
        std::mem::take(&mut state.changes)
    }

    #[cfg(test)]
    fn take(&self) -> Option<Update> {
        let changes = self.take_updates();
        changes
            .views
            .into_values()
            .next()
            .map(|(revision, body)| Update::View(revision, body.map(|body| *body)))
            .or(changes.clear.then_some(Update::Clear))
    }

    fn starting(&self) {
        self.state.lock().unwrap().ready = false;
    }

    fn initialized_without_view(&self) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            state.ready = true;
            if state.failure.take().is_some() && !state.posted {
                state.posted = self.notify();
            }
        }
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
    /// Views that were replaced or removed, for the dock to fade out.
    gone: Vec<(SectionKey, View)>,
    /// A fixed view for screenshots, shown without a companion.
    still: BTreeMap<SectionKey, View>,
    pub(crate) still_clock: Option<ClockFace>,
    still_icons: BTreeMap<(Id, u16), std::sync::Arc<Bitmap>>,
    environment: Option<wisp_plugin_api::Environment>,
    failed_starts: BTreeSet<Id>,
    settings: settings::ConfigValues,
    // --- Now tiles and notifications ---
    notices: Vec<QueuedNotice>,
    /// The latest launcher rows from each plugin, waiting for the launcher.
    launcher: BTreeMap<Id, LauncherUpdate>,
}

/// Workers arrive in plugin ID order. A plugin participates once it publishes a face.
fn first_clock<'a>(
    plugins: impl IntoIterator<Item = (Id, Option<&'a (u64, ClockFace)>)>,
) -> Option<(Id, u64, &'a ClockFace)> {
    plugins
        .into_iter()
        .find_map(|(id, clock)| clock.map(|(generation, face)| (id, *generation, face)))
}

impl Host {
    pub(crate) fn configure(
        &mut self,
        hwnd: HWND,
        config: &BTreeMap<String, bool>,
        settings: settings::ConfigValues,
        data: impl FnOnce() -> PathBuf,
    ) -> bool {
        let environment = self.environment.clone();
        let changed = self.configure_with(
            config,
            disabled,
            |root, id| Worker::start(hwnd, root, id, settings.get(id.as_str()).cloned(), environment.clone()),
            data,
        );
        for (id, worker) in &self.workers {
            worker.update_settings(settings.get(id.as_str()));
            if let Some(environment) = &self.environment {
                worker.update_environment(environment);
            }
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
        let old_face = self.clock_face().cloned();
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
                let mut worker = self.workers.remove(&id).unwrap();
                self.gone.extend(std::mem::take(&mut worker.views));
                worker.stop();
                self.closing.insert(id, worker);
            }
        }
        let len = self.sections.len();
        self.sections
            .retain(|slots| self.workers.contains_key(&slots.id.plugin()) || self.still.contains_key(&slots.id));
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
        len != self.sections.len() || old_face.as_ref() != self.clock_face()
    }

    pub(crate) fn has_workers(&self) -> bool {
        !self.workers.is_empty()
    }

    pub(crate) fn environment(&mut self, environment: wisp_plugin_api::Environment) {
        if self.environment.as_ref() != Some(&environment) {
            for worker in self.workers.values() {
                worker.update_environment(&environment);
            }
            self.environment = Some(environment);
        }
    }

    pub(crate) fn retarget(&self, hwnd: HWND) {
        for worker in self.workers.values().chain(self.closing.values()) {
            worker.mailbox.retarget(hwnd);
        }
    }

    pub(crate) fn take_updates(&mut self, hwnd: HWND) -> (bool, bool) {
        let old_face = self.clock_face().cloned();
        self.closing.retain(|_, worker| !worker.finished());
        self.waiting.retain(|id, root| {
            if self.closing.contains_key(id) {
                return true;
            }
            if let Some(worker) = Worker::start(
                hwnd,
                root,
                *id,
                self.settings.get(id.as_str()).cloned(),
                self.environment.clone(),
            ) {
                if let Some(environment) = &self.environment {
                    worker.update_environment(environment);
                }
                self.workers.insert(*id, worker);
            } else {
                self.failed_starts.insert(*id);
            }
            false
        });
        let mut changed = false;
        let mut layout = false;
        let mut notices = Vec::new();
        let mut launcher = Vec::new();
        for (id, worker) in &mut self.workers {
            let changes = worker.mailbox.take_updates();
            // A restart's clear and the new companion's first rows can arrive
            // together: drop the old rows, then keep the new ones.
            if changes.clear {
                launcher.push((*id, None));
            }
            if let Some(update) = changes.launcher {
                launcher.push((*id, Some(update)));
            }
            if changes.clear {
                changed |= !worker.views.is_empty()
                    || !worker.attention.is_empty()
                    || !worker.icons.is_empty()
                    || !worker.tiles.is_empty();
                self.gone.extend(std::mem::take(&mut worker.views));
                worker.clock = None;
                worker.attention.clear();
                worker.icons.clear();
                worker.tiles.clear();
            }
            if let Some(keys) = changes.keys {
                worker.keys = keys;
            }
            if let Some((generation, face)) = changes.clock {
                worker.clock = face.map(|face| (generation, face));
            }
            changed |= !changes.icons.is_empty();
            worker.icons.extend(changes.icons);
            for (section, (revision, body)) in changes.views {
                let Some(&key) = worker.keys.get(section.index()) else {
                    continue;
                };
                if let Some(body) = body {
                    let previous = worker.views.get(&key);
                    changed |= previous.is_none_or(|old| old.body != *body);
                    // A live timeline keeps counting from the first time the
                    // same view arrived, so a redundant update never rewinds it.
                    let updated = previous
                        .filter(|old| old.body == *body)
                        .map_or_else(std::time::Instant::now, |old| old.updated);
                    let old = worker.views.insert(
                        key,
                        View {
                            revision,
                            body: *body,
                            updated,
                        },
                    );
                    self.gone.extend(old.map(|old| (key, old)));
                } else if let Some(old) = worker.views.remove(&key) {
                    changed = true;
                    self.gone.push((key, old));
                }
            }
            for (section, active) in changes.attention {
                if let Some(&key) = worker.keys.get(section.index()) {
                    changed |= if active {
                        worker.attention.insert(key)
                    } else {
                        worker.attention.remove(&key)
                    };
                }
            }
            // --- Now tiles and notifications ---
            for (tile, (revision, view)) in changes.tiles {
                match view {
                    Some(body) => {
                        changed |= worker
                            .tiles
                            .get(&tile)
                            .is_none_or(|old| old.revision != revision || old.body != body);
                        worker.tiles.insert(tile, TileView { revision, body });
                    }
                    None => changed |= worker.tiles.remove(&tile).is_some(),
                }
            }
            if !changes.notices.is_empty() {
                let name = worker.mailbox.name();
                notices.extend(changes.notices.into_iter().map(|notice| QueuedNotice {
                    plugin: *id,
                    generation: notice.generation,
                    name: name.clone(),
                    title: notice.title,
                    body: notice.body,
                    action: notice.action,
                }));
            }
            // --- end Now tiles and notifications ---
            let before = self.sections.len();
            self.sections
                .retain(|slots| slots.id.plugin() != *id || worker.views.contains_key(&slots.id));
            layout |= self.sections.len() != before;
            for &key in worker.keys.iter() {
                let Some(view) = worker.views.get(&key) else { continue };
                let slots = Slots::of(key, &view.body);
                if let Some(existing) = self.sections.iter_mut().find(|existing| existing.id == key) {
                    layout |= *existing != slots;
                    *existing = slots;
                } else {
                    self.sections.push(slots);
                    layout = true;
                }
            }
        }
        // A stalled UI thread can let a few accepted notices queue up.
        for notice in notices {
            if self.notices.len() < 8 {
                self.notices.push(notice);
            }
        }
        for (id, update) in launcher {
            use std::collections::btree_map::Entry;
            match (self.launcher.entry(id), update) {
                (Entry::Occupied(mut entry), Some(update))
                    if entry.get().id == update.id && entry.get().epoch == update.epoch =>
                {
                    let current = entry.get_mut();
                    current.items.extend(update.items);
                    current.done |= update.done;
                }
                (entry, Some(update)) => {
                    entry.insert_entry(update);
                }
                (Entry::Occupied(entry), None) => {
                    entry.remove();
                }
                (Entry::Vacant(_), None) => {}
            }
        }
        (changed || old_face.as_ref() != self.clock_face(), layout)
    }

    fn active_clock(&self) -> Option<(Id, u64, &ClockFace)> {
        first_clock(self.workers.iter().map(|(&id, worker)| (id, worker.clock.as_ref())))
    }

    pub(crate) fn clock_face(&self) -> Option<&ClockFace> {
        self.still_clock
            .as_ref()
            .or_else(|| self.active_clock().map(|(_, _, face)| face))
    }

    pub(crate) fn clock_target(&self) -> Option<(Id, u64)> {
        let (id, generation, _) = self.active_clock()?;
        Some((id, generation))
    }

    pub(crate) fn clock_activate(&self, input: ClockInput) -> bool {
        let Some((id, generation)) = self.clock_target() else {
            return false;
        };
        self.workers[&id].clock_activate(generation, input);
        true
    }

    // --- Now tiles and notifications ---

    /// Every running plugin's Now tiles, in plugin then tile order.
    pub(crate) fn tiles(&self) -> Vec<TileEntry> {
        self.workers
            .iter()
            .flat_map(|(plugin, worker)| {
                worker.tiles.iter().map(move |(index, view)| TileEntry {
                    plugin: *plugin,
                    index: *index,
                    view: view.body.clone(),
                })
            })
            .collect()
    }

    /// Sends a tile click only while the tile still shows that action.
    pub(crate) fn activate_tile(&self, plugin: Id, tile: TileIndex, action: u16) -> bool {
        let Some(worker) = self.workers.get(&plugin) else {
            return false;
        };
        let Some(view) = worker.tiles.get(&tile) else {
            return false;
        };
        if view.body.action != Some(action) {
            return false;
        }
        worker.tile_activate(view.revision, action);
        true
    }

    pub(crate) fn notification_activate(&self, plugin: Id, generation: u64, action: u16) -> bool {
        let Some(worker) = self.workers.get(&plugin) else {
            return false;
        };
        worker.notification_activate(generation, action);
        true
    }

    pub(crate) fn take_notices(&mut self) -> Vec<QueuedNotice> {
        std::mem::take(&mut self.notices)
    }

    // --- end Now tiles and notifications ---

    /// The launcher rows that arrived since the last call.
    pub(crate) fn take_launcher_results(&mut self) -> Vec<(Id, LauncherUpdate)> {
        std::mem::take(&mut self.launcher).into_iter().collect()
    }

    pub(crate) fn has_launcher_results(&self) -> bool {
        !self.launcher.is_empty()
    }

    /// Asks `id` for launcher results. A newer query supersedes an older one.
    pub(crate) fn query(&mut self, id: Id, query: wisp_plugin_api::Number, text: wisp_plugin_api::QueryText) {
        if let Some(worker) = self.workers.get(&id) {
            worker.query(query, text);
        }
    }

    /// Opens a launcher result with the same request and reply as a dock action.
    pub(crate) fn open_result(&mut self, id: Id, query: wisp_plugin_api::Number, action: u16) {
        if let Some(worker) = self.workers.get(&id) {
            worker.open_result(query, action);
        }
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

    /// The views that left the dock or changed since the last call.
    pub(crate) fn take_gone(&mut self) -> Vec<(SectionKey, View)> {
        std::mem::take(&mut self.gone)
    }

    pub(crate) fn sections(&self) -> &[Slots] {
        &self.sections
    }

    pub(crate) fn view(&self, id: SectionKey) -> Option<&View> {
        self.workers
            .get(&id.plugin())
            .and_then(|worker| worker.views.get(&id))
            .or_else(|| self.still.get(&id))
    }

    pub(crate) fn icon(&self, plugin: Id, id: u16) -> Option<&std::sync::Arc<Bitmap>> {
        self.workers
            .get(&plugin)
            .and_then(|worker| worker.icons.get(&id))
            .or_else(|| self.still_icons.get(&(plugin, id)))
    }

    /// Shows a view without starting a companion. Screenshot runs only.
    pub(crate) fn show_still(&mut self, id: SectionKey, body: DockView) -> bool {
        let slots = Slots::of(id, &body);
        let revision = Revision {
            generation: 0,
            section: wisp_plugin_api::Section::FIRST,
            number: wisp_plugin_api::Number::MIN,
        };
        self.still.insert(
            id,
            View {
                revision,
                body,
                updated: std::time::Instant::now(),
            },
        );
        if let Some(existing) = self.sections.iter_mut().find(|section| section.id == id) {
            *existing = slots;
            false
        } else {
            self.sections.push(slots);
            true
        }
    }

    pub(crate) fn still_icon(&mut self, plugin: Id, id: u16, image: &wisp_plugin_api::IconImage) {
        self.still_icons
            .insert((plugin, id), std::sync::Arc::new(Bitmap::decode(image)));
    }

    pub(crate) fn attention(&self, id: SectionKey) -> bool {
        self.workers
            .get(&id.plugin())
            .is_some_and(|worker| worker.attention.contains(&id))
    }

    pub(crate) fn has_attention(&self) -> bool {
        self.clock_face().is_some_and(|face| face.attention)
            || self.workers.values().any(|worker| !worker.attention.is_empty())
    }

    pub(crate) fn acknowledge(&mut self, id: SectionKey) -> bool {
        self.workers
            .get_mut(&id.plugin())
            .is_some_and(|worker| worker.attention.remove(&id))
    }

    /// Sends a shortcut press to a running plugin by its manifest index.
    pub(crate) fn shortcut(&self, plugin: Id, shortcut: u8) -> bool {
        let Some(worker) = self.workers.get(&plugin) else {
            return false;
        };
        worker.shortcut(shortcut);
        true
    }

    pub(crate) fn scroll(&self, id: SectionKey, part: u8, notches: Option<NonZeroI16>) -> bool {
        let Some(worker) = self.workers.get(&id.plugin()) else {
            return false;
        };
        let Some(view) = worker.views.get(&id) else {
            return false;
        };
        let Some(action) = view.body.scroll_at(usize::from(part)) else {
            return false;
        };
        if let Some(notches) = notches {
            worker.scroll(view.revision, part, action, notches);
        }
        true
    }

    pub(crate) fn menu(&self, id: SectionKey, revision: Revision, action: Action) -> Option<HostAction> {
        let worker = self.workers.get(&id.plugin())?;
        if !worker.views.get(&id).is_some_and(|view| {
            view.revision.generation == revision.generation
                && view.body.menu.iter().any(|item| item.action() == Some(action))
        }) {
            return None;
        }
        match action {
            Action::OpenNow => Some(HostAction::OpenNow),
            Action::OpenLauncher => Some(HostAction::OpenLauncher),
            Action::OpenApp(index) => worker.open.get(usize::from(index)).cloned().map(HostAction::OpenApp),
            Action::Plugin(action) => {
                worker.menu(revision, action);
                None
            }
        }
    }

    pub(crate) fn activate(&self, id: SectionKey, revision: Revision, action: Action) -> Option<HostAction> {
        let worker = self.workers.get(&id.plugin())?;
        if !worker
            .views
            .get(&id)
            .is_some_and(|view| view.revision == revision && view.body.has_action(action))
        {
            return None;
        }
        match action {
            Action::OpenNow => Some(HostAction::OpenNow),
            Action::OpenLauncher => Some(HostAction::OpenLauncher),
            Action::OpenApp(index) => worker.open.get(usize::from(index)).cloned().map(HostAction::OpenApp),
            Action::Plugin(action) => {
                worker.activate(revision, action);
                None
            }
        }
    }
}

/// A Segoe Fluent Icons glyph for a built-in plugin icon. Custom and app
/// icons are drawn from images instead.
pub(crate) fn icon_glyph(icon: &wisp_plugin_api::Icon) -> &'static str {
    use wisp_plugin_api::Icon;
    match icon {
        Icon::Music => "\u{E8D6}",
        Icon::Play => "\u{F5B0}",
        Icon::Pause => "\u{F8AE}",
        Icon::Previous => "\u{F8AC}",
        Icon::Next => "\u{F8AD}",
        Icon::Timer => "\u{E916}",
        Icon::Game => "\u{E7FC}",
        Icon::Note => "\u{E70B}",
        _ => "\u{ECAA}",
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
            "id = 'other@wisp'\napi = '0.2'\nextension = 'tray-flyout'\npresentation = 'list'\nname = 'Other'",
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
            section: wisp_plugin_api::Section::FIRST,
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
                launcher: Vec::new(),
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
    fn launcher_providers_come_from_enabled_executable_plugins() {
        let data = tempfile::tempdir().unwrap();
        let folder = data.path().join("plugins/clip@wisp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("plugin.toml"),
            "id = 'clip@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'clip.exe'\n[launcher]\nname = 'Clipboard'\nkeyword = 'cb'\nglobal = true",
        )
        .unwrap();
        let id = Id::parse("clip@wisp").unwrap();
        let config = BTreeMap::from([("clip@wisp".to_string(), true)]);
        let (_, presenters) = resolve(&config, &BTreeMap::new(), data.path());
        assert_eq!(
            presenters.launcher,
            [LauncherPlugin {
                id,
                name: "Clipboard".into(),
                keyword: Some("cb".into()),
                global: true,
            }]
        );
        let off = BTreeMap::from([("clip@wisp".to_string(), false)]);
        assert!(resolve(&off, &BTreeMap::new(), data.path()).1.launcher.is_empty());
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
                    section: wisp_plugin_api::Section::FIRST,
                    number: wisp_plugin_api::Number::new(number).unwrap(),
                },
                Some(body),
            )
        };
        mailbox.publish(view(1));
        mailbox.attention(wisp_plugin_api::Section::FIRST, true);
        mailbox.publish(view(2));
        let changes = mailbox.take_updates();
        assert!(
            matches!(changes.views.get(&wisp_plugin_api::Section::FIRST), Some((revision, Some(_))) if revision.number.get() == 2)
        );
        assert_eq!(changes.attention.get(&wisp_plugin_api::Section::FIRST), Some(&true));
        mailbox.publish(Update::Clear);
        mailbox.publish(view(3));
        let changes = mailbox.take_updates();
        assert!(changes.clear);
        assert!(changes.attention.is_empty());
    }

    #[test]
    fn mailbox_coalesces_each_section_and_drops_icons_on_restart() {
        use wisp_plugin_api::{IconFormat, IconImage, Number, Section};
        let mailbox = Mailbox::new(HWND::default());
        let other = Section::new(1).unwrap();
        let view = |section, number| {
            Update::View(
                Revision {
                    generation: 1,
                    section,
                    number: Number::new(number).unwrap(),
                },
                None,
            )
        };
        mailbox.publish(view(Section::FIRST, 1));
        mailbox.publish(view(other, 1));
        mailbox.publish(view(Section::FIRST, 2));
        mailbox.attention(other, true);
        let changes = mailbox.take_updates();
        assert_eq!(changes.views.len(), 2);
        assert_eq!(changes.views[&Section::FIRST].0.number.get(), 2);
        assert_eq!(changes.views[&other].0.number.get(), 1);
        assert!(changes.attention[&other]);

        mailbox.icon(19, &IconImage::new(1, IconFormat::Rgba, &[250, 10, 20, 255]).unwrap());
        let bitmap = mailbox.take_updates().icons.remove(&19).unwrap();
        assert_eq!(&*bitmap.pixels, &[20, 10, 250, 255]);
        mailbox.icon(20, &IconImage::new(1, IconFormat::Mask, &[128]).unwrap());
        mailbox.publish(Update::Clear);
        let changes = mailbox.take_updates();
        assert!(changes.clear && changes.icons.is_empty());
    }

    #[test]
    fn notices_burst_then_refill_one_per_ten_seconds() {
        let start = std::time::Instant::now();
        let mut limit = NotifyLimit::new(start);
        assert_eq!([0; 3].map(|_| limit.allow(start)), [true; 3]);
        assert!(!limit.allow(start));
        assert!(!limit.allow(start + std::time::Duration::from_secs(9)));
        assert!(limit.allow(start + std::time::Duration::from_secs(10)));
        assert!(!limit.allow(start + std::time::Duration::from_secs(10)));
    }

    #[test]
    fn clock_owner_uses_the_first_available_face() {
        let a = Id::parse("a@wisp").unwrap();
        let b = Id::parse("b@wisp").unwrap();
        let face_a = (
            7,
            ClockFace {
                text: None,
                caption: None,
                progress: Some(10),
                attention: false,
            },
        );
        let face_b = (
            8,
            ClockFace {
                text: None,
                caption: None,
                progress: None,
                attention: false,
            },
        );
        assert_eq!(
            first_clock([(a, Some(&face_a)), (b, Some(&face_b))]),
            Some((a, 7, &face_a.1))
        );
        assert_eq!(first_clock([(a, None), (b, Some(&face_b))]), Some((b, 8, &face_b.1)));
        assert_eq!(first_clock([(a, None), (b, None)]), None);
    }

    #[test]
    fn clock_mailbox_keeps_the_latest_face_and_resets_at_disconnect() {
        let mailbox = Mailbox::new(HWND::default());
        let face = ClockFace {
            attention: true,
            ..ClockFace::default()
        };
        mailbox.clock(1, Some(face.clone()));
        mailbox.clock(1, None);
        assert_eq!(mailbox.take_updates().clock, Some((1, None)));

        mailbox.clock(1, Some(face.clone()));
        mailbox.publish(Update::Clear);
        let changes = mailbox.take_updates();
        assert!(changes.clear && changes.clock.is_none());

        mailbox.publish(Update::Clear);
        mailbox.clock(2, Some(face.clone()));
        let changes = mailbox.take_updates();
        assert!(changes.clear);
        assert_eq!(changes.clock, Some((2, Some(face))));
    }

    #[test]
    fn mailbox_keeps_the_latest_tile_and_bounds_notices() {
        use wisp_plugin_api::{Number, Text};
        let mailbox = Mailbox::new(HWND::default());
        let revision = |n| TileRevision {
            generation: 1,
            tile: TileIndex::FIRST,
            number: Number::new(n).unwrap(),
        };
        let tile = |label: &str| Tile::new(Text::new(label).unwrap());
        mailbox.tile(revision(1), Some(tile("A")));
        mailbox.tile(revision(2), Some(tile("B")));
        let notice = |title: &str| mailbox.notice(1, Text::new(title).unwrap(), Text::new("Body").unwrap(), Some(1));
        notice("First");
        let changes = mailbox.take_updates();
        assert_eq!(changes.tiles[&TileIndex::FIRST].1.as_ref().unwrap().label.as_str(), "B");
        assert_eq!(changes.notices.len(), 1);
        // Two tokens remain after the burst; later notices are dropped.
        for title in ["Second", "Third", "Fourth"] {
            notice(title);
        }
        let changes = mailbox.take_updates();
        assert_eq!(
            changes
                .notices
                .iter()
                .map(|notice| notice.title.as_str())
                .collect::<Vec<_>>(),
            ["Second", "Third"]
        );
        mailbox.tile(revision(3), None);
        mailbox.publish(Update::Clear);
        let changes = mailbox.take_updates();
        assert!(changes.clear && changes.tiles.is_empty() && changes.notices.is_empty());
    }

    #[test]
    fn mailbox_coalesces_and_posts_again_only_after_drain() {
        let mailbox = Mailbox::new(HWND::default());
        let view = |number| {
            Update::View(
                Revision {
                    generation: 1,
                    section: wisp_plugin_api::Section::FIRST,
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

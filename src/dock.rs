//! Independent, nonactivating app dock on the message-loop thread.

#[path = "dock/dodge.rs"]
mod dodge;

#[path = "dock/artwork.rs"]
mod artwork;
#[path = "dock/attention.rs"]
mod attention;
#[path = "dock/calendar.rs"]
mod calendar;
#[path = "dock/desktops.rs"]
mod desktops;
#[path = "dock/flyout.rs"]
mod flyout;
#[path = "dock/flyout_menu.rs"]
mod flyout_menu;
#[path = "dock/flyout_presenter.rs"]
mod flyout_presenter;
#[path = "dock/glide.rs"]
mod glide;
pub(crate) use flyout_presenter::Presenter as TrayFlyoutPresenter;
#[path = "dock/fullscreen.rs"]
pub(crate) mod fullscreen;
#[path = "dock/jump_lists.rs"]
mod jump_lists;
#[path = "dock/keys.rs"]
mod keys;
#[path = "dock/logic.rs"]
pub(crate) mod logic;
#[path = "dock/menu.rs"]
mod menu;
#[path = "dock/mock.rs"]
pub(crate) mod mock;
#[path = "dock/motion.rs"]
mod motion;
#[path = "dock/moves.rs"]
mod moves;
#[path = "dock/pins.rs"]
pub(crate) mod pins;
#[path = "dock/poll.rs"]
mod poll;
#[path = "dock/presenter.rs"]
mod presenter;
#[path = "dock/quick_link.rs"]
mod quick_link;
#[path = "dock/render.rs"]
mod render;
#[path = "dock/reveal.rs"]
mod reveal;
#[path = "dock/slide.rs"]
mod slide;
#[path = "dock/space.rs"]
pub mod space;
#[path = "dock/swipe.rs"]
mod swipe;
#[path = "dock/tips.rs"]
mod tips;

#[path = "dock/status.rs"]
mod status;
#[path = "dock/thumbnails.rs"]
mod thumbnails;
#[path = "dock/tray.rs"]
mod tray;
#[path = "dock/warmth.rs"]
mod warmth;
#[path = "dock/window_list.rs"]
mod window_list;

use flyout_menu::{ProcessIdentity, forward_flyout_menu_event, poll_flyout_clicks};
use fullscreen::{
    edge_blocked_by_fullscreen, fullscreen_foreground, is_fullscreen_on_monitor, is_shell_surface, is_switcher,
    sample_fullscreen_foreground, track_foreground, untrack_foreground,
};
use menu::{AppMenu, ContextHit, chevron_track, context_hit};

/// Reserved extent in DIPs at the default app icon size: a height across the
/// bottom, a width down a side.
pub const DEFAULT_RESERVED_EXTENT: f32 = logic::HEIGHT + 2.0 * logic::MARGIN;

/// The gap below the dock for the launcher at the bottom, in DIPs.
pub fn margin(config: &crate::config::Config) -> f32 {
    (config.dock_margin as f32).min(logic::MAX_MARGIN) * logic::layout_scale(config.dock_icon_size as f32)
}

use crate::deferred::{Deferred, Queue};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{
    CoTaskMemFree,
    StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, GetDoubleClickTime, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_SHIFT,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, GUID, Result, w};

use crate::commands::open_windows::{self, Window};
use crate::config::{Backdrop, WindowListMode};
use crate::indexer::{AppEntry, IconPixels};
use crate::theme::{Palette, Tint};
use crate::tray_host::{self, Action, TrayHost};

use crate::messages::WM_APP_FRAME;
use crate::messages::WM_ARTWORK;
use crate::messages::WM_CLOSE_FLYOUT;
pub(crate) use crate::messages::WM_DOCK_DRAIN;
/// Asks the owner to list apps again, for an app installed since the last scan.
pub use crate::messages::WM_DOCK_RESCAN;
/// Asks the owner to show the Windows taskbar for a moment, for icons the
/// dock lacks.
pub use crate::messages::WM_DOCK_SHOW_TASKBAR;
pub(crate) use crate::messages::WM_DOCK_WAKE;
use crate::messages::WM_FLYOUT_MENU;
use crate::messages::WM_RADIOS;
use crate::messages::WM_REFRESH;
pub use crate::messages::WM_SHOW_LAUNCHER;
pub use crate::messages::WM_SHOW_NOW;
use crate::messages::{WM_DOCK_BEHIND, WM_DOCK_DESKTOP, WM_DOCK_DODGE, WM_DOCK_NUMBER, WM_DOCK_STATUS};
/// The tray host's icons changed.
use crate::messages::{WM_PLUGIN_RESULTS, WM_PLUGINS_CHANGED, WM_TRAY_CHANGED};
/// Shows a notification icon's tooltip after a short hover.
const TIP_TIMER: usize = 104;
const TIP_MS: u32 = 450;
/// Tooltips wrap past this width, in DIPs.
const TIP_MAX: f32 = 320.0;
/// Lists an app's windows after the same hover, and hides it once the pointer
/// has left both the list and the dock.
const WINDOWS_TIMER: usize = 107;
const WINDOWS_HIDE_TIMER: usize = 108;
const WINDOWS_HIDE_MS: u32 = 220;
const CARD_HIDE_TIMER: usize = 114;
/// Advances a hover card's marquee and live timeline while it shows.
const CARD_ANIM_TIMER: usize = 115;
const CARD_ANIM_MS: u32 = 50;
/// A playing timeline still updates under reduced motion, once a second.
const CARD_ANIM_REDUCED_MS: u32 = 1000;
/// Fires once when a held press on a swipeable card may reorder.
const LIFT_TIMER: usize = 116;
/// Reads beside the dock once a newly active window has settled.
const STRIP_TIMER: usize = 118;
/// How long the screen must settle before the strip is read.
const STRIP_MS: u32 = 120;
/// A steady stream of changes, such as a dragged window, still gets a
/// reading this often.
const STRIP_MOST: Duration = Duration::from_millis(400);
/// A second reading follows each first one, after window and desktop
/// animations Windows plays on its own have ended.
const STRIP_AGAIN_MS: u32 = 350;
/// A desktop switch slides the old desktop away first, so its reading waits
/// longer.
const STRIP_DESKTOP_MS: u32 = 300;
/// Looks again at the light past the dock's edge while a window sits there,
/// since a tab switch or a scrolled page changes it without moving anything.
const LEAK_TIMER: usize = STRIP_TIMER + 1;
const LEAK_POLL_MS: u32 = 500;
/// The slowest the leak poll gets while what covers the edge holds still.
const LEAK_POLL_MAX_MS: u32 = 2000;
const DESKTOP_GLASS_TIMER: usize = LEAK_TIMER + 1;
/// The last timer ID handled by the dock's wndproc.
const LAST_TIMER: usize = DESKTOP_GLASS_TIMER;
const REFRESH_TIMER: usize = 101;
/// WM_REFRESH's wParam when only other apps' windows changed.
const REFRESH_WINDOWS: usize = 1;
/// WM_REFRESH's wParam when a newly shown UAC prompt needs attention.
const REFRESH_ATTENTION: usize = 2;
/// Shell hook notifications delivered via `RegisterWindowMessageW("SHELLHOOK")`.
const HSHELL_WINDOWCREATED: usize = 1;
const HSHELL_WINDOWDESTROYED: usize = 2;
const HSHELL_WINDOWACTIVATED: usize = 4;
const HSHELL_RUDEAPPACTIVATED: usize = 0x8004;
const HSHELL_FLASH: usize = 0x8006;

static SHELL_HOOK_MSG: AtomicU32 = AtomicU32::new(0);

pub(crate) fn is_shell_hook_message(msg: u32) -> bool {
    let hook = SHELL_HOOK_MSG.load(Ordering::Relaxed);
    hook != 0 && msg == hook
}

pub(crate) fn message_queue_lparam_key(msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if is_shell_hook_message(msg) || (msg == WM_REFRESH && wp.0 == REFRESH_ATTENTION) {
        lp.0
    } else {
        0
    }
}

fn init_shell_hook_message() -> u32 {
    let cached = SHELL_HOOK_MSG.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let msg = unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) };
    if msg != 0 {
        SHELL_HOOK_MSG.store(msg, Ordering::Relaxed);
    }
    msg
}
/// Watches the pointer for the bottom edge while the dock is hidden, and
/// for leaving while it shows.
const POLL_TIMER: usize = 102;
const POLL_MS: u32 = 100;
/// Polls faster while the pointer moves in the lower part of a screen and the
/// dock is hidden, so the dock starts to slide in soon after the pointer
/// reaches the edge.
const NEAR_POLL_MS: u32 = 15;
/// Fast polls without pointer movement before the dock goes back to the slow
/// poll. Windows then wakes it on the next movement (`WM_INPUT`), so a
/// resting pointer costs what it does far from the edge.
const STILL_POLLS: u8 = 4;
/// Polls the pointer may spend away from the dock before it hides.
const HIDE_AFTER: u8 = 5;
/// Hides the desktop pill after a scroll.
const DESKTOP_TIMER: usize = 106;
/// Fires as each minute starts, for the clock.
const CLOCK_TIMER: usize = 109;
const DODGE_TIMER: usize = 110;
/// A dock that stays visible and isn't in use checks for fullscreen apps at
/// this rate; its clock, volume and battery update from events.
const QUIET_POLL_MS: u32 = 500;
const DESKTOP_PILL_MS: u32 = 1100;
/// Wheel input right after a switch is the same flick, not another request.
const DESKTOP_PAUSE: Duration = Duration::from_millis(300);
thread_local! {
    static EVENT_TARGET: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// The hook on the foreground app's window moves, and that app's process.
    /// Whether the foreground window covered its screen at the last move.
    static FOREGROUND_FULLSCREEN: Cell<bool> = const { Cell::new(false) };
    /// The flyout while an icon's menu opened from it is shown. Window events
    /// and the mouse hook report to it only then.
    static FLYOUT_MENU_TARGET: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// Monotonic focus sequence per window, so minimizing a focused window
    /// remembers it as the one to restore next even after Windows drops it in z-order.
    static RECENT_FOREGROUND: RefCell<RecentFocus> = RefCell::new(RecentFocus::default());
}

const MAX_RECENT_FOCUS: usize = 256;

#[derive(Default)]
struct RecentFocus {
    seq: u64,
    windows: HashMap<isize, u64>,
}

impl RecentFocus {
    fn record(&mut self, hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        if !self.windows.contains_key(&hwnd)
            && self.windows.len() >= MAX_RECENT_FOCUS
            && let Some((&oldest, _)) = self.windows.iter().min_by_key(|&(_, &seq)| seq)
        {
            self.windows.remove(&oldest);
        }
        self.seq = self.seq.wrapping_add(1);
        self.windows.insert(hwnd, self.seq);
    }

    fn get(&self, hwnd: isize) -> u64 {
        self.windows.get(&hwnd).copied().unwrap_or(0)
    }

    fn forget_destroyed(&mut self, hwnd: isize, event: u32, object: i32, child: i32) {
        if event == EVENT_OBJECT_DESTROY && object == OBJID_WINDOW.0 && child == 0 {
            self.windows.remove(&hwnd);
        }
    }

    fn retain_live(&mut self, mut is_live: impl FnMut(isize) -> bool) {
        self.windows.retain(|&hwnd, _| is_live(hwnd));
    }

    fn clear(&mut self) {
        self.seq = 0;
        self.windows.clear();
    }
}

fn record_window_focus(hwnd: isize) {
    RECENT_FOREGROUND.with(|recent| recent.borrow_mut().record(hwnd));
}

fn window_focus_seq(hwnd: isize) -> u64 {
    RECENT_FOREGROUND.with(|recent| recent.borrow().get(hwnd))
}

#[derive(Clone)]
pub(super) struct Item {
    app: AppEntry,
    is_uac: bool,
    key: Option<String>,
    exe_icon: Option<String>,
    windows: Vec<Window>,
    /// Live z-order (frontmost first), kept separate from preview column order.
    z_order: Vec<isize>,
}

impl Item {
    fn new(app: AppEntry, is_uac: bool) -> Self {
        let key = (!is_uac).then(|| app.id.to_ascii_lowercase());
        let exe_icon = app.path.as_ref().map(|path| format!("exe:{}", path.to_lowercase()));
        Self {
            app,
            is_uac,
            key,
            exe_icon,
            windows: Vec::new(),
            z_order: Vec::new(),
        }
    }

    /// What the window list calls a window: its title, or the app's name
    /// when it has none.
    fn window_row(&self, window: &Window) -> String {
        match window.title.trim() {
            "" => self.app.name.clone(),
            title => title.to_string(),
        }
    }
}

/// Work that waits on the user or another program: menus and launches,
/// which can show UAC. It runs with the dock's state released, so the dock
/// keeps painting and updating, and Windows can't reenter a borrowed state.
enum Outside {
    AppMenu(Box<AppMenu>),
    PluginMenu(crate::plugins::SectionKey, crate::plugins::Revision, menu::PluginMenu),
    Chevron { owner: HWND },
    QuickLink { point: POINT, edge: logic::Edge },
    Launch(Launch),
}

/// What a menu choice asks of the dock's state afterwards.
enum AfterMenu {
    TogglePin(String),
    Plugin(
        crate::plugins::SectionKey,
        crate::plugins::Revision,
        wisp_plugin_api::Action,
    ),
    /// The host's own menu item, which opens Settings on its Plugins page.
    OpenPlugins,
}

impl Outside {
    fn run(self, hwnd: HWND) -> Option<AfterMenu> {
        match self {
            Outside::AppMenu(menu) => (*menu).track(hwnd),
            Outside::PluginMenu(id, revision, items) => items.track(hwnd).map(|choice| match choice {
                menu::PluginMenuChoice::Plugin(action) => AfterMenu::Plugin(id, revision, action),
                menu::PluginMenuChoice::OpenPlugins => AfterMenu::OpenPlugins,
            }),
            Outside::Chevron { owner } => {
                chevron_track(hwnd, owner);
                None
            }
            Outside::QuickLink { point, edge } => {
                quick_link::track(hwnd, point, edge);
                None
            }
            Outside::Launch(launch) => {
                launch.run();
                None
            }
        }
    }
}

struct Launch {
    app: AppEntry,
    /// The index knows the app, so it starts by its ID.
    known: bool,
    admin: bool,
    owner: HWND,
}

impl Launch {
    fn run(self) {
        let Launch {
            app,
            known,
            admin,
            owner,
        } = self;
        let shortcut = app.shortcut_file();
        let result = if let Some(file) = shortcut {
            crate::launch::shortcut(file, admin)
        } else if known {
            crate::launch::app(&app.id, app.path.as_deref(), admin)
        } else if let Some(path) = &app.path {
            if admin {
                crate::launch::app(&app.id, Some(path), true)
            } else {
                crate::launch::open(path)
            }
        } else {
            crate::launch::app(&app.id, None, admin)
        };
        if let Err(error) = result
            && !crate::launch::is_cancelled(&error)
        {
            eprintln!("Dock launch: {error}");
            if admin || shortcut.is_some() {
                // Some apps, such as most Store apps, cannot run elevated.
                crate::tray::notify(
                    owner,
                    &if admin {
                        format!("Could not run {} as administrator", app.name)
                    } else {
                        format!("Could not open {}", app.name)
                    },
                    &error.message(),
                    true,
                );
            }
        }
    }
}

/// The dock's popup windows, stored in each one's extra window bytes.
#[derive(Clone, Copy)]
enum Popup {
    Flyout = 1,
    Tip = 2,
    Windows = 3,
}

struct WindowId {
    exe: String,
    aumid: Option<String>,
    read: Instant,
}

/// How long a window's app ID is trusted. Some apps, such as browsers for
/// their web apps, set it after their window appears.
const WINDOW_ID_TTL: Duration = Duration::from_secs(2);

/// Fires [`CLOCK_TIMER`] just after the next minute starts.
fn arm_clock(hwnd: HWND) {
    unsafe {
        let now = windows::Win32::System::SystemInformation::GetLocalTime();
        let into_minute = u32::from(now.wSecond) * 1000 + u32::from(now.wMilliseconds);
        SetTimer(Some(hwnd), CLOCK_TIMER, 60_000 - into_minute.min(59_999) + 20, None);
    }
}

/// Whether two rows show the same apps with the same windows, in the same order.
fn same_apps_and_windows(a: &[Item], b: &[Item]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.is_uac == b.is_uac
                && (a.is_uac || a.app.id == b.app.id)
                && a.windows.iter().map(|w| w.hwnd).eq(b.windows.iter().map(|w| w.hwnd))
        })
}

/// Identifies the pins, so app matches made for other pins are dropped.
fn pins_key(pins: &[AppEntry]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for pin in pins {
        pin.id.hash(&mut hasher);
        pin.path.hash(&mut hasher);
        pin.shortcut.hash(&mut hasher);
    }
    hasher.finish()
}

enum PressTarget {
    App(String),
    Section(logic::Section),
}

/// What a held press lifts: an app slot or a dock part, or a part-less section
/// such as the launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LiftId {
    App(String),
    Part(logic::Part),
    Section(logic::Section),
}

impl LiftId {
    /// Whether this lift belongs to the app slot `id`.
    fn lifts_app(&self, id: &str) -> bool {
        matches!(self, Self::App(lifted) if lifted == id)
    }

    /// Whether this lift belongs to `part`, directly or by its section.
    fn lifts_part(&self, part: logic::Part) -> bool {
        match self {
            Self::Part(lifted) => *lifted == part,
            Self::Section(lifted) => *lifted == part.section(),
            Self::App(_) => false,
        }
    }

    /// Whether this lift belongs to the part-less `section`.
    fn lifts_section(&self, section: logic::Section) -> bool {
        matches!(self, Self::Section(lifted) if *lifted == section)
    }
}

struct Press {
    target: PressTarget,
    sections: Vec<logic::Section>,
    /// The pointer's screen coordinate along the row when pressed, so a dock
    /// relayout under it cannot look like travel.
    origin: i32,
    /// When the press began, so a drag can tell a swipe from a held reorder.
    started: Instant,
    dragging: bool,
    /// A press on a card that offers a swipe.
    swipe: Option<SwipePress>,
    /// What this press lifts once held or dragged.
    lift: Option<LiftId>,
    /// An app press that now carries the whole apps section instead of
    /// reordering inside it.
    group: bool,
    order: Vec<Option<String>>,
    pins: Vec<AppEntry>,
}

/// A press on a card that can swipe, until it becomes one.
#[derive(Clone, Copy)]
struct SwipePress {
    id: crate::plugins::SectionKey,
    revision: crate::plugins::Revision,
    actions: wisp_plugin_api::Swipe,
    /// The cover's offset from rest, in DIPs, following the pointer.
    offset: f32,
    /// Set once the press is a swipe rather than a click or a reorder.
    active: bool,
}

/// The cover settling back to rest after a swipe is released.
struct SwipeSettle {
    id: crate::plugins::SectionKey,
    offset: crate::motion::Tween,
}

/// A held item lifting while it waits to be reordered.
struct Lift {
    id: LiftId,
    level: crate::motion::Tween,
}

/// A plugin section that left the dock, shown while its place closes.
pub(super) struct Leaving {
    pub slots: crate::plugins::Slots,
    pub view: crate::plugins::View,
}

/// A plugin card fading out under the one that replaced it.
pub(super) struct CardFade {
    pub id: crate::plugins::SectionKey,
    pub view: crate::plugins::View,
    pub level: crate::motion::Tween,
}

/// Where the dock last came to rest. A dock that moved to another screen or
/// changed scale starts over there.
struct Rest {
    place: (isize, logic::Edge, u32, u32),
    layout: glide::Layout,
    row: logic::RowLayout<'static>,
}

#[derive(Clone)]
pub(super) struct AppExit {
    pub(super) app: AppEntry,
    pub(super) key: Option<String>,
    pub(super) exe_icon: Option<String>,
    /// A labelled button's key and title.
    pub(super) button: Option<(glide::ButtonKey, String)>,
    pub(super) motion: motion::Motion,
}

#[derive(Clone, Copy)]
pub(super) struct TrayMotion {
    pub(super) fade: motion::Motion,
    pub(super) cell: Option<(motion::Motion, motion::Motion)>,
    pub(super) inline: Option<motion::Motion>,
}

#[derive(Clone)]
pub(super) struct TrayExit {
    pub(super) shown: tray::Shown,
    pub(super) motion: TrayMotion,
}

#[derive(Clone, Copy, PartialEq)]
enum TrayPosition {
    Inline(f32),
    Hidden(f32, f32),
}

fn tray_positions(
    shown: &[tray::Shown],
    inline: &[usize],
    hidden: &[usize],
    layout: motion::FlyoutLayout,
) -> HashMap<tray_host::Key, TrayPosition> {
    inline
        .iter()
        .enumerate()
        .map(|(rank, &index)| (shown[index].icon.key(), TrayPosition::Inline(rank as f32)))
        .chain(hidden.iter().enumerate().map(|(rank, &index)| {
            let (x, y) = layout.origin(rank);
            (shown[index].icon.key(), TrayPosition::Hidden(x, y))
        }))
        .collect()
}

impl TrayMotion {
    fn position(self, now: Instant) -> Option<TrayPosition> {
        if let Some(inline) = self.inline {
            Some(TrayPosition::Inline(inline.value(now).0))
        } else {
            self.cell
                .map(|(x, y)| TrayPosition::Hidden(x.value(now).0, y.value(now).0))
        }
    }

    fn between(from: TrayPosition, to: TrayPosition, fade: motion::Motion) -> Self {
        let axis = |from, to| fade.axis(from, to);
        let mut transition = Self {
            fade,
            cell: None,
            inline: None,
        };
        match (from, to) {
            (TrayPosition::Inline(from), TrayPosition::Inline(to)) => transition.inline = Some(axis(from, to)),
            (TrayPosition::Hidden(x, y), TrayPosition::Hidden(tx, ty)) => {
                transition.cell = Some((axis(x, tx), axis(y, ty)));
            }
            _ => unreachable!("tray positions must share a layout"),
        }
        transition
    }
}

/// What the tip popup shows over a dock part.
enum Card {
    /// The clock's month, cities and timer.
    Clock(calendar::Card),
    /// A plugin section's hover card, already measured.
    Hover(render::HoverLayout),
}

struct State {
    win_number_keys: bool,
    hwnd: HWND,
    owner: HWND,
    apps: Vec<AppEntry>,
    icons: HashMap<String, Arc<IconPixels>>,
    shield: Option<Arc<IconPixels>>,
    artwork: artwork::Artwork,
    items: Vec<Item>,
    presenter: Option<presenter::Labelled>,
    buttons: Vec<presenter::Button>,
    button_width: f32,
    window_order: presenter::WindowOrder,
    labelled_foreground: isize,
    pinned: Vec<AppEntry>,
    order: Vec<logic::Section>,
    press: Option<Press>,
    suppress_click: bool,
    /// The cover settling back after a swipe release.
    swipe_settle: Option<SwipeSettle>,
    /// The held card lifting, then settling back.
    lift: Option<Lift>,
    motion_sample: Instant,
    app_motion: HashMap<Option<String>, motion::Motion>,
    app_exits: Vec<AppExit>,
    /// The dock's own move from one layout to the next.
    glide: Option<glide::Glide>,
    /// This frame of it, measured from the window's start.
    shown: Option<glide::Layout>,
    rest: Option<Rest>,
    leaving: Vec<Leaving>,
    /// The row before the last change, for the built-in sections it took away.
    left_row: Option<logic::RowLayout<'static>>,
    card_fades: Vec<CardFade>,
    /// When a card's text last changed, so one that keeps changing doesn't keep fading.
    card_changed: HashMap<crate::plugins::SectionKey, Instant>,
    palette: Palette,
    /// The palette before `behind` thickened its fill.
    base_palette: Palette,
    glass_fade: Option<crate::theme::Fade<(Palette, crate::theme::Leak)>>,
    /// The light drawn spilling onto the glass from just past its inner edge.
    leak: crate::theme::Leak,
    /// The light last read along that edge, drawn only on light glass.
    leak_read: crate::theme::Leak,
    /// The glass last chosen: dusk, or the theme's own.
    dusk: bool,
    /// What was last seen where the dock rests, which sets how thick its fill must be.
    behind: crate::theme::Behind,
    /// Which reading of the screen is the latest asked for, and where a
    /// reading lands when the thread that takes it is done.
    behind_reader: crate::theme::BehindReader,
    leak_poll: bool,
    /// The leak poll's current interval: it slows while the light holds.
    leak_poll_ms: u32,
    desktop_glass_pending: bool,
    deferred_material: Option<(bool, Backdrop, Option<Tint>)>,
    glass_paused: bool,
    backdrop: Backdrop,
    /// The user's dock color, kept so system theme changes reapply it.
    tint: Option<Tint>,
    dark: bool,
    material: Option<crate::theme::MaterialKey>,
    window_list_mode: WindowListMode,
    app_icon_size: f32,
    renderer: render::Renderer,
    dpi: u32,
    hover: Option<usize>,
    visible: bool,
    fullscreen: bool,
    dodge_watch: Option<dodge::Watch>,
    overlapped: bool,
    fullscreen_reveal: Option<HWND>,
    scheduled: bool,
    scroll: usize,
    capacity: usize,
    status: status::Status,
    status_placement: logic::StatusPlacement,
    radios: status::Radios,
    percent_width: f32,
    radio_worker: status::RadioWorker,
    hover_part: Option<logic::Part>,
    hover_part_level: crate::motion::Tween,
    /// The pointer touched the bottom edge, so the dock slid in.
    revealed: bool,
    away: u8,
    /// The poll timer's current interval.
    poll_ms: u32,
    /// The pointer at the last poll, and how many fast polls in a row found it
    /// there.
    last_cursor: POINT,
    still_polls: u8,
    /// Labelled from idle polling: valid only since the last eligible poll.
    edge_previous: Option<(POINT, Instant)>,
    /// Where the pointer revealed the dock: it stays on that screen while it
    /// shows, even if the pointer carries on to the screen below.
    reveal_at: Option<POINT>,
    /// Where the dock shows, from `dock_screen`.
    screen: ScreenChoice,
    /// The bounds of the screen the dock stays on, or `None` while it follows
    /// the pointer.
    fixed: Option<RECT>,
    /// Bounds of the monitor used by the latest placement.
    monitor_bounds: RECT,
    /// Do not slide a side HWND across a monitor seam to hide it.
    slide_off_edge: bool,
    /// Consumed crossing, retained while the pointer rests at this shared edge.
    edge_held: Option<(RECT, std::ops::Range<i32>)>,
    /// Windows reports the next pointer movement, while the pointer rests in
    /// the lower part of a screen and the dock is hidden.
    listening: bool,
    /// Stays revealed regardless of the pointer, for the demo's screenshots,
    /// optionally at another DPI than the monitor's.
    held: bool,
    /// Whether the dock hides until the pointer touches its screen edge. When
    /// false it stays on the primary screen.
    autohide: bool,
    /// Locked hidden by the dock shortcut: does not reveal until unlocked.
    locked: bool,
    over_fullscreen: bool,
    /// The gap between the dock and its screen edge, in DIPs at the default icon size.
    margin: f32,
    /// Which screen edge the dock sits on, from `dock_edge`.
    edge: logic::Edge,
    dodge_windows: bool,
    search_button: bool,
    suspended: bool,
    animations_enabled: bool,
    held_dpi: Option<u32>,
    /// Where the window rests, in physical pixels, and when it began sliding there.
    top: i32,
    slide: Option<Instant>,
    slide_from: f32,
    slide_to: f32,
    /// How fast it already moved as the slide began, per whole slide.
    slide_speed: f32,
    hover_levels: Vec<crate::motion::Tween>,
    hover_tick: Option<Instant>,
    /// Wheel delta over the volume not yet spent on a whole percent.
    wheel: i32,
    /// Wheel delta with Shift held not yet spent on scrolling the apps by one.
    scroll_wheel: i32,
    /// Wheel travel toward the next desktop switch, and when the last one happened.
    desktop_travel: i32,
    desktop_switched: Option<Instant>,
    /// The desktops the pill above the dock shows, while it shows.
    desktop_pill: Option<desktops::Desktops>,
    /// The dock's left edge on screen, in physical pixels.
    left: i32,
    width: i32,
    surface_rect: Option<RECT>,
    /// Hosts the notification area while the taskbar is hidden.
    tray_host: Option<TrayHost>,
    plugins: crate::plugins::Host,
    plugin_budget: f32,
    tray: Vec<tray::Shown>,
    tray_motion: HashMap<tray_host::Key, TrayMotion>,
    tray_exits: Vec<TrayExit>,
    /// Indices into `tray` of the icons shown in the dock itself.
    inline: Vec<usize>,
    /// Indices into `tray` of the icons left for the flyout, in cell order.
    hidden: Vec<usize>,
    /// Lists the notification icons missing from the dock above the chevron.
    flyout: HWND,
    flyout_open: bool,
    flyout_reveal: reveal::Reveal,
    windows_reveal: reveal::Reveal,
    tip_reveal: reveal::Reveal,
    /// Keeps hover popups warm while the pointer moves along the dock.
    hover_warmth: warmth::Warmth,
    flyout_hover: Option<usize>,
    flyout_columns: usize,
    flyout_limit: usize,
    flyout_presenter: TrayFlyoutPresenter,
    flyout_scroll: f32,
    flyout_list_size: (f32, f32),
    flyout_labels: Vec<(String, f32)>,
    /// The process whose menu was opened from the flyout. The flyout stays
    /// open beside it, and closes when the menu closes or on a click outside both.
    flyout_menu: Option<ProcessIdentity>,
    /// Processes found to descend from [`State::flyout_menu`], such as
    /// Steam's `steamwebhelper.exe`, which draws Steam's menu.
    flyout_kin: Vec<ProcessIdentity>,
    /// The app's menu windows seen since the right-click. Once the last one
    /// closes, the flyout closes too.
    flyout_menus: Vec<HWND>,
    /// Whether the last press landed on Wisp's own windows, so a menu that
    /// closes because of it leaves the flyout open.
    flyout_own_press: bool,
    /// Watches Win32 menu popups and mouse presses while a menu is shown.
    flyout_hooks: Option<(HWINEVENTHOOK, HHOOK)>,
    flyout_renderer: render::Renderer,
    tip: HWND,
    tip_renderer: render::Renderer,
    /// What the pointer rests on, and the text the tooltip shows for it.
    tip_target: Option<tray::Tip>,
    /// The item a warm pause is waiting to swap the tooltip to.
    tip_pending: Option<tray::Tip>,
    tip_text: String,
    /// The clock's calendar or a plugin's hover card while its tooltip shows it.
    card: Option<Card>,
    card_aim: logic::PointerTrail,
    card_hover: Option<usize>,
    /// Cities the clock's card shows the time in.
    clock_zones: Vec<String>,
    plugin_wheel: Option<(logic::Part, i32)>,
    clock_wheel: Option<((crate::plugins::Id, u64), i32)>,
    /// The window list above the hovered app icon: which slot it belongs to,
    /// its rows and their windows, and the row under the pointer.
    windows: HWND,
    windows_renderer: render::Renderer,
    name_hook: HWINEVENTHOOK,
    windows_slot: Option<usize>,
    /// The app a warm pause is waiting to swap the window list to.
    windows_pending: Option<usize>,
    windows_rows: Vec<String>,
    windows_targets: Vec<isize>,
    /// How the window titles fill the list's columns.
    windows_list: logic::ListGrid,
    /// Live previews and their fade, owned for the popup's lifetime.
    thumbnails: thumbnails::Thumbnails,
    /// Pointer trajectory for keeping open previews while moving diagonally to them.
    windows_aim: logic::PointerTrail,
    /// Windows currently requesting user attention (`HSHELL_FLASH` or UAC).
    attention: logic::AttentionTracker,
    attention_pulse: bool,
    scroll_to_attention: bool,
    /// Each window's program and app ID, read once and checked again after
    /// [`WINDOW_ID_TTL`]: reading an app ID asks the shell.
    window_ids: HashMap<isize, WindowId>,
    /// Apps matched to a program and app ID. Cleared when apps or pins change.
    app_matches: HashMap<(String, Option<String>), Option<AppEntry>>,
    /// App IDs the dock asked a rescan for, so each asks once.
    unlisted_ids: HashSet<String>,
    /// The pins `app_matches` was built for.
    matched_pins: u64,
    /// A scheduled refresh must lay the dock out again, not only rescan windows.
    relayout: bool,
    /// Set while a window-change refresh runs: it may skip layout and redraw
    /// when no app, window or status changed.
    layout_unchanged_ok: bool,
    /// A hidden scan changed the apps without laying the dock out for them.
    layout_stale: bool,
    windows_hover: Option<usize>,
    /// The preview close target beneath the pointer.
    windows_close_hover: Option<usize>,
    /// The last click on a notification icon, to tell double clicks.
    tray_click: Option<(tray_host::Key, Instant)>,
    /// The demo's flyout and its hovered icon, applied as icons arrive.
    held_flyout: Option<Option<usize>>,
    /// The demo's held plugin part, applied again as plugin sections arrive.
    held_plugin: Option<logic::Part>,
}

type DockMessage = (HWND, u32, WPARAM, LPARAM);
type PendingMessages = Queue<(isize, u32, usize, isize), DockMessage>;

struct StateCell {
    state: Deferred<State>,
    messages: RefCell<PendingMessages>,
    /// Menus and launches waiting on the user run with the state released.
    /// While one runs, the dock must outlive it.
    modal: Cell<u32>,
    /// Messages that could drop the dock, held until no menu or launch runs.
    owner_messages: RefCell<Vec<DockMessage>>,
}
impl std::ops::Deref for StateCell {
    type Target = Deferred<State>;
    fn deref(&self) -> &Self::Target {
        &self.state
    }
}
impl StateCell {
    fn new(state: State) -> Self {
        Self {
            state: Deferred::new(state),
            messages: RefCell::new(Queue::new()),
            modal: Cell::new(0),
            owner_messages: RefCell::new(Vec::new()),
        }
    }

    /// Runs `outside` with the state released, then applies what it asks of the state.
    fn run_outside(&self, hwnd: HWND, outside: Outside) {
        let refresh = !matches!(&outside, Outside::PluginMenu(..));
        self.modal.set(self.modal.get() + 1);
        let after = outside.run(hwnd);
        self.modal.set(self.modal.get() - 1);
        self.run(None, move |s| {
            match &after {
                Some(AfterMenu::TogglePin(id)) => s.toggle_pin(id),
                Some(AfterMenu::Plugin(id, revision, action)) => {
                    if let Some(host) = s.plugins.menu(*id, *revision, *action) {
                        s.host_action(*id, host);
                    }
                }
                Some(AfterMenu::OpenPlugins) => {
                    if let Err(error) = crate::launch::settings_page(crate::native_settings::PLUGINS) {
                        crate::tray::notify(s.owner, "Could not open Settings", &error.message(), true);
                    }
                }
                _ => {}
            }
            if refresh {
                // The menu's choice may have closed, started or ended apps.
                s.refresh();
            }
        });
        if self.modal.get() == 0 {
            for (owner, msg, wp, lp) in self.owner_messages.take() {
                unsafe {
                    let _ = PostMessageW(Some(owner), msg, wp, lp);
                }
            }
        }
    }
    fn defer_message(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
        let msg = if msg == WM_INPUT { WM_DOCK_WAKE } else { msg };
        if retain_message(msg) {
            let lp = if matches!(msg, WM_DPICHANGED | WM_SETTINGCHANGE | WM_POWERBROADCAST | WM_DOCK_WAKE) {
                LPARAM(0)
            } else {
                lp
            };
            let lp_key = message_queue_lparam_key(msg, wp, lp);
            let key = (hwnd.0 as isize, msg, wp.0, lp_key);
            let value = (hwnd, msg, wp, lp);
            let mut messages = self.messages.borrow_mut();
            if msg == WM_DOCK_NUMBER {
                messages.append(key, value);
            } else {
                messages.push(key, value);
            }
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_DOCK_DRAIN, WPARAM(0), LPARAM(0));
            }
        }
    }
    fn drain(&self) {
        self.state.drain();
        if self.try_borrow_mut().is_err() {
            return;
        }
        loop {
            let next = self.messages.borrow_mut().pop();
            let Some((hwnd, msg, wp, lp)) = next else {
                break;
            };
            unsafe {
                let _ = PostMessageW(Some(hwnd), msg, wp, lp);
            }
        }
    }
}

/// Only retain scalar payloads: DPI/setting pointers expire with SendMessage.
/// Dock handlers recompute placement and material without using those pointers.
pub(crate) fn retain_message(msg: u32) -> bool {
    if is_shell_hook_message(msg) {
        return true;
    }
    matches!(
        msg,
        WM_TIMER
            | WM_CLOSE
            | WM_MOUSELEAVE
            | WM_REFRESH
            | WM_DOCK_DODGE
            | WM_ARTWORK
            | WM_DOCK_BEHIND
            | WM_DOCK_DESKTOP
            | WM_DOCK_STATUS
            | WM_DOCK_NUMBER
            | WM_TRAY_CHANGED
            | WM_PLUGINS_CHANGED
            | WM_RADIOS
            | WM_CLOSE_FLYOUT
            | WM_FLYOUT_MENU
            | WM_DOCK_WAKE
            | WM_PAINT
            | WM_DISPLAYCHANGE
            | WM_SHOWWINDOW
            | WM_DPICHANGED
            | WM_SETTINGCHANGE
            | WM_THEMECHANGED
            | WM_POWERBROADCAST
            | WM_CAPTURECHANGED
            | WM_ACTIVATE
    )
}

/// Where the dock shows: `dock_screen` in the config.
#[derive(Clone, Debug, PartialEq)]
pub enum ScreenChoice {
    /// The screen whose bottom edge the pointer touches. A dock that stays
    /// visible uses the main screen.
    Pointer,
    Main,
    /// A screen by its [`crate::screens::Screen::id`]. The main screen stands
    /// in while it isn't connected.
    Named(String),
}

impl ScreenChoice {
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "" | crate::screens::POINTER => Self::Pointer,
            crate::screens::MAIN => Self::Main,
            id => Self::Named(id.to_owned()),
        }
    }

    /// The dock's fixed screen, or `None` when it follows the pointer.
    pub fn fixed_bounds(&self, autohide: bool) -> Option<RECT> {
        match self {
            Self::Pointer if autohide => None,
            Self::Named(id) => crate::screens::find(id)
                .map(|screen| screen.bounds)
                .or_else(crate::screens::main),
            _ => crate::screens::main(),
        }
    }
}

/// The screen the dock stays on, and whether the user chose it, for the
/// launcher and for the threads that keep its space and hide the taskbar.
static SCREEN: std::sync::Mutex<(Option<RECT>, bool)> = std::sync::Mutex::new((None, false));

/// The bounds of the screen the dock stays on, or `None` while it follows
/// the pointer.
pub fn fixed_screen() -> Option<RECT> {
    SCREEN.lock().map_or(None, |screen| screen.0)
}

/// The screen the user chose for the dock, if they chose one.
pub fn chosen_screen() -> Option<RECT> {
    SCREEN.lock().map_or(None, |screen| screen.0.filter(|_| screen.1))
}

/// Dock settings prepared before entering the state mutation.
#[derive(Clone)]
pub struct DockConfig {
    presenter: Option<presenter::Labelled>,
    tray: TrayFlyoutPresenter,
    win_number_keys: bool,
    clock_zones: Vec<String>,
    placement: logic::StatusPlacement,
    order: Vec<logic::Section>,
    plugins: std::collections::BTreeMap<String, bool>,
    plugin_settings: crate::plugins::settings::ConfigValues,
    launcher: Vec<crate::plugins::LauncherPlugin>,
    size: f32,
    mode: WindowListMode,
    search: bool,
    autohide: bool,
    over_fullscreen: bool,
    dodge_windows: bool,
    screen: ScreenChoice,
    margin: f32,
    edge: logic::Edge,
}
fn append_plugin_sections(order: &mut Vec<logic::Section>, slots: &[crate::plugins::Slots]) {
    for slot in slots {
        let section = logic::Section::Plugin(slot.id);
        if !order.contains(&section) {
            order.push(section);
        }
    }
}

impl From<&crate::config::Config> for DockConfig {
    fn from(config: &crate::config::Config) -> Self {
        let placement = logic::StatusPlacement::new(&config.dock_status_group, &config.dock_status_icons);
        let order = logic::section_order(config.dock_order.iter().map(String::as_str));
        let (plugins, presenters) =
            crate::plugins::resolve(&config.plugins, &config.plugin_settings, &crate::util::data_path());
        let size = (config.dock_icon_size as f32).clamp(logic::MIN_APP_ICON_SIZE, logic::MAX_APP_ICON_SIZE);
        let mode = config.window_list;
        let search = config.dock_search_button;
        let autohide = config.dock_autohide;
        let dodge_windows = autohide && config.dock_dodge_windows;
        let screen = ScreenChoice::parse(&config.dock_screen);
        let margin = (config.dock_margin as f32).min(logic::MAX_MARGIN);
        let edge = logic::Edge::parse(&config.dock_edge);
        Self {
            presenter: presenters.labelled_icons.map(presenter::Labelled::new),
            tray: presenters
                .tray_list
                .map_or(TrayFlyoutPresenter::Grid, |max_width| TrayFlyoutPresenter::List {
                    max_width,
                }),
            plugin_settings: config.plugin_settings.clone(),
            launcher: presenters.launcher,
            win_number_keys: config.win_number_keys,
            clock_zones: config.clock_zones.clone(),
            placement,
            order,
            plugins,
            size,
            mode,
            search,
            autohide,
            over_fullscreen: config.dock_over_fullscreen,
            dodge_windows,
            screen,
            margin,
            edge,
        }
    }
}

/// Own on the launcher's message-loop thread. Never borrows Launcher from its wndproc.
pub struct Dock {
    hwnd: HWND,
    shared: bool,
    shell_hook: bool,
    popups: Vec<HWND>,
    state: Box<StateCell>,
    hooks: Vec<HWINEVENTHOOK>,
    desktop_watch: Option<desktops::Watch>,
    autohide: Cell<bool>,
    locked: Cell<bool>,
    app_icon_size: Cell<f32>,
    presenter: Cell<Option<presenter::Labelled>>,
    margin: Cell<f32>,
    edge: Cell<logic::Edge>,
    /// Launcher providers among the enabled plugins.
    launcher_plugins: Vec<crate::plugins::LauncherPlugin>,
}

impl Dock {
    pub fn new(owner: HWND) -> Result<Self> {
        Self::create(owner, false)
    }

    pub fn on_surface(owner: HWND) -> Result<Self> {
        Self::create(owner, true)
    }

    fn create(owner: HWND, shared: bool) -> Result<Self> {
        // A new state starts following the pointer, so a previous dock's
        // screen must not outlive it.
        if let Ok(mut screen) = SCREEN.lock() {
            *screen = (None, false);
        }
        if EVENT_TARGET.with(|target| !target.get().is_invalid()) {
            return Err(Error::new(E_FAIL, "A dock already exists on this thread"));
        }
        RECENT_FOREGROUND.with(|recent| recent.borrow_mut().clear());
        let mut state = Box::new(StateCell::new(State {
            win_number_keys: false,
            hwnd: HWND::default(),
            owner,
            apps: Vec::new(),
            icons: HashMap::new(),
            shield: None,
            artwork: artwork::Artwork::default(),
            items: Vec::new(),
            presenter: None,
            buttons: Vec::new(),
            button_width: 0.0,
            window_order: presenter::WindowOrder::default(),
            labelled_foreground: 0,
            pinned: load_pins(),
            order: logic::DEFAULT_ORDER.to_vec(),
            press: None,
            suppress_click: false,
            swipe_settle: None,
            lift: None,
            motion_sample: Instant::now(),
            app_motion: HashMap::new(),
            app_exits: Vec::new(),
            glide: None,
            shown: None,
            rest: None,
            leaving: Vec::new(),
            left_row: None,
            card_fades: Vec::new(),
            card_changed: HashMap::new(),
            palette: Palette::new(true, true),
            base_palette: Palette::new(true, true),
            glass_fade: None,
            leak: crate::theme::Leak::default(),
            leak_read: crate::theme::Leak::default(),
            dusk: false,
            behind: crate::theme::Behind::any(),
            behind_reader: Default::default(),
            leak_poll: false,
            leak_poll_ms: LEAK_POLL_MS,
            desktop_glass_pending: false,
            deferred_material: None,
            glass_paused: false,
            backdrop: Backdrop::Acrylic,
            tint: None,
            dark: true,
            material: None,
            window_list_mode: WindowListMode::default(),
            app_icon_size: logic::DEFAULT_APP_ICON_SIZE,
            renderer: render::Renderer::new()?,
            dpi: 96,
            hover: None,
            visible: false,
            fullscreen: false,
            dodge_watch: None,
            overlapped: false,
            fullscreen_reveal: None,
            scheduled: false,
            scroll: 0,
            capacity: usize::MAX,
            status: status::read(logic::StatusPlacement {
                group: [false; 4],
                icons: [false; 4],
            }),
            status_placement: logic::StatusPlacement {
                group: [false; 4],
                icons: [false; 4],
            },
            radios: status::Radios::default(),
            percent_width: 28.0,
            radio_worker: status::RadioWorker::default(),
            hover_part: None,
            hover_part_level: crate::motion::Tween::rest(0.0),
            revealed: false,
            away: 0,
            poll_ms: POLL_MS,
            last_cursor: POINT::default(),
            still_polls: 0,
            edge_previous: None,
            reveal_at: None,
            screen: ScreenChoice::Pointer,
            fixed: None,
            monitor_bounds: RECT::default(),
            slide_off_edge: true,
            edge_held: None,
            listening: false,
            held: false,
            autohide: true,
            locked: false,
            over_fullscreen: false,
            margin: logic::MARGIN,
            edge: logic::Edge::Bottom,
            dodge_windows: false,
            search_button: true,
            suspended: false,
            animations_enabled: !crate::motion::reduced(),
            held_dpi: None,
            top: 0,
            slide: None,
            slide_from: 0.0,
            slide_to: 0.0,
            slide_speed: 0.0,
            hover_levels: Vec::new(),
            hover_tick: None,
            wheel: 0,
            scroll_wheel: 0,
            desktop_travel: 0,
            desktop_switched: None,
            desktop_pill: None,
            left: 0,
            width: 0,
            surface_rect: None,
            tray_host: None,
            plugins: crate::plugins::Host::default(),
            plugin_budget: f32::INFINITY,
            tray: Vec::new(),
            tray_motion: HashMap::new(),
            tray_exits: Vec::new(),
            inline: Vec::new(),
            hidden: Vec::new(),
            flyout: HWND::default(),
            flyout_open: false,
            flyout_reveal: reveal::Reveal::default(),
            windows_reveal: reveal::Reveal::default(),
            tip_reveal: reveal::Reveal::default(),
            hover_warmth: warmth::Warmth::default(),
            flyout_hover: None,
            flyout_columns: logic::FLYOUT_COLUMNS,
            flyout_limit: usize::MAX,
            flyout_presenter: TrayFlyoutPresenter::Grid,
            flyout_scroll: 0.0,
            flyout_list_size: (0.0, 0.0),
            flyout_labels: Vec::new(),
            flyout_menu: None,
            flyout_kin: Vec::new(),
            flyout_menus: Vec::new(),
            flyout_own_press: false,
            flyout_hooks: None,
            flyout_renderer: render::Renderer::new()?,
            tip: HWND::default(),
            tip_renderer: render::Renderer::new()?,
            tip_target: None,
            tip_pending: None,
            tip_text: String::new(),
            card: None,
            card_aim: logic::PointerTrail::default(),
            card_hover: None,
            clock_zones: Vec::new(),
            plugin_wheel: None,
            clock_wheel: None,
            windows: HWND::default(),
            windows_renderer: render::Renderer::new()?,
            name_hook: HWINEVENTHOOK::default(),
            windows_slot: None,
            windows_pending: None,
            windows_rows: Vec::new(),
            windows_targets: Vec::new(),
            windows_list: logic::ListGrid::default(),
            thumbnails: thumbnails::Thumbnails::new(),
            windows_aim: logic::PointerTrail::default(),
            attention: logic::AttentionTracker::default(),
            attention_pulse: false,
            scroll_to_attention: false,
            window_ids: HashMap::new(),
            app_matches: HashMap::new(),
            unlisted_ids: HashSet::new(),
            matched_pins: 0,
            relayout: false,
            layout_unchanged_ok: false,
            layout_stale: false,
            windows_hover: None,
            windows_close_hover: None,
            tray_click: None,
            held_flyout: None,
            held_plugin: None,
        }));
        let instance = unsafe { GetModuleHandleW(None)? };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("Wisp.Dock"),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&class) } == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return Err(Error::from_thread());
        }
        let hwnd = if shared {
            unsafe {
                SetWindowLongPtrW(owner, GWLP_USERDATA, (&raw mut *state) as isize);
            }
            owner
        } else {
            unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                    class.lpszClassName,
                    w!("Wisp Dock"),
                    WS_POPUP | WS_CAPTION,
                    0,
                    0,
                    64,
                    44,
                    None,
                    None,
                    Some(instance.into()),
                    Some((&raw mut *state).cast()),
                )?
            }
        };
        init_shell_hook_message();
        unsafe { DragAcceptFiles(hwnd, true) };
        let shell_hook = unsafe { RegisterShellHookWindow(hwnd) }.as_bool();
        state.borrow_mut().hwnd = hwnd;
        let mut dock = Self {
            hwnd,
            shared,
            shell_hook,
            popups: Vec::new(),
            state,
            hooks: Vec::new(),
            desktop_watch: None,
            autohide: Cell::new(true),
            locked: Cell::new(false),
            app_icon_size: Cell::new(logic::DEFAULT_APP_ICON_SIZE),
            presenter: Cell::new(None),
            margin: Cell::new(logic::MARGIN),
            edge: Cell::new(logic::Edge::Bottom),
            launcher_plugins: Vec::new(),
        };
        // The flyout and tooltips are owned by the dock, so they stay above it.
        let popup = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(popup_wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("Wisp.DockPopup"),
            hCursor: class.hCursor,
            // Which popup a window is: see `Popup`.
            cbWndExtra: size_of::<isize>() as i32,
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&popup) } == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return Err(Error::from_thread());
        }
        for (kind, style, title) in [
            // The flyout takes focus, for Esc and closing on a click elsewhere.
            (Popup::Flyout, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("Notification area")),
            (
                Popup::Tip,
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("Wisp Dock tooltip"),
            ),
            // The window list takes clicks, but not the focus.
            (
                Popup::Windows,
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("Wisp Dock windows"),
            ),
        ] {
            let window = unsafe {
                CreateWindowExW(
                    style,
                    popup.lpszClassName,
                    title,
                    WS_POPUP | WS_CAPTION,
                    0,
                    0,
                    1,
                    1,
                    Some(hwnd),
                    None,
                    Some(instance.into()),
                    Some((&raw mut *dock.state).cast()),
                )?
            };
            dock.popups.push(window);
            unsafe {
                SetWindowLongPtrW(window, WINDOW_LONG_PTR_INDEX(0), kind as isize);
            }
            let mut s = dock.state.borrow_mut();
            match kind {
                Popup::Flyout => s.flyout = window,
                Popup::Tip => s.tip = window,
                Popup::Windows => s.windows = window,
            }
        }
        EVENT_TARGET.with(|target| target.set(hwnd));
        dock.desktop_watch = desktops::Watch::new(hwnd, WM_DOCK_DESKTOP);
        crate::commands::audio::notify_level_changes(hwnd, WM_DOCK_STATUS);
        arm_clock(hwnd);
        remember_foreground(unsafe { GetForegroundWindow() });
        track_foreground();
        for (first, last) in [
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            // Minimizing and restoring changes what shows beside the dock.
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            // Windows on other desktops are cloaked, so switching desktops changes the apps.
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ] {
            let hook = unsafe {
                SetWinEventHook(
                    first,
                    last,
                    None,
                    Some(window_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if hook.is_invalid() {
                return Err(Error::from_thread());
            }
            dock.hooks.push(hook);
        }
        dock.apply_theme(true, Backdrop::Acrylic, None);
        dock.refresh();
        Ok(dock)
    }

    fn native_rect(&self) -> RECT {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rect);
        }
        rect
    }
    fn update<R>(&self, key: Option<&'static str>, op: impl FnOnce(&mut State) -> R + 'static) -> Option<R> {
        let result = self.state.run(key, op);
        if result.is_none() {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_DOCK_DRAIN, WPARAM(0), LPARAM(0));
            }
        }
        self.state.drain();
        result
    }

    /// Keep ownership changes out of a standalone dock's modal stack as well.
    /// Returns false when idle so the caller can handle the message normally.
    pub fn defer_owner_message(&self, key: &'static str, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
        if self.state.modal.get() > 0 {
            if let Ok(s) = self.state.try_borrow() {
                self.state.owner_messages.borrow_mut().push((s.owner, msg, wp, lp));
                return true;
            }
        } else if self.state.try_borrow_mut().is_ok() {
            return false;
        }
        self.update(Some(key), move |s| unsafe {
            let _ = PostMessageW(Some(s.owner), msg, wp, lp);
        });
        true
    }

    /// Whether the dock is in the middle of a change and cannot draw now.
    pub fn busy(&self) -> bool {
        self.state.try_borrow_mut().is_err()
    }

    pub fn draw_on(&mut self, rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget) -> Result<()> {
        // A render target belongs to this frame: skip it while busy and invalidate for a later paint.
        let result = if let Ok(mut s) = self.state.try_borrow_mut() {
            s.paint(Some(rt))
        } else {
            crate::flicker_log::note(crate::flicker_log::Event::RowSkipped, [0; 5]);
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            Ok(())
        };
        self.state.drain();
        result
    }

    /// Draws the dock's light on the launcher's glass at `opacity`.
    pub fn light_on(
        &mut self,
        rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget,
        opacity: f32,
    ) -> Result<()> {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return Ok(());
        };
        if s.leak.is_none() {
            return Ok(());
        }
        let (edge, leak, palette) = (s.edge, s.leak, s.palette);
        s.renderer.light_on(rt, edge, &leak, &palette, opacity)
    }

    pub fn shared(&self) -> bool {
        self.shared
    }

    /// Which screen edge this dock sits on.
    pub fn edge(&self) -> logic::Edge {
        self.edge.get()
    }

    pub fn dispatch(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { wndproc(self.hwnd, msg, wp, lp) }
    }

    /// Passes on a setting, theme or power broadcast the owner received. A
    /// dock on the owner's window has no window of its own to hear one, so it
    /// would miss animation effects turning off and the battery's changes.
    /// A dock with its own window hears the broadcast itself.
    pub fn on_broadcast(&self, msg: u32, wp: WPARAM, morphing: bool) {
        if !self.shared {
            return;
        }
        if morphing {
            // The launcher applies both materials when the morph ends.
            self.update(Some("broadcast_during_morph"), move |s| match msg {
                WM_POWERBROADCAST => s.update_status(),
                WM_SETTINGCHANGE => s.sync_animations(),
                _ => {}
            });
        } else {
            self.dispatch(msg, wp, LPARAM(0));
        }
    }

    pub fn owns_message(msg: u32, wp: WPARAM) -> bool {
        is_shell_hook_message(msg)
            || msg == WM_TIMER && (REFRESH_TIMER..=LAST_TIMER).contains(&wp.0)
            || matches!(
                msg,
                WM_DOCK_DODGE
                    | WM_REFRESH
                    | WM_ARTWORK
                    | WM_DOCK_BEHIND
                    | WM_DOCK_DESKTOP
                    | WM_DOCK_STATUS
                    | WM_TRAY_CHANGED
                    | WM_PLUGINS_CHANGED
                    | WM_RADIOS
                    | WM_INPUT
                    | WM_DOCK_DRAIN
                    | WM_DOCK_WAKE
                    | WM_CLOSE_FLYOUT
            )
    }

    pub fn painted_palette(&self) -> Option<Palette> {
        self.state.try_borrow().ok().map(|state| state.palette)
    }

    pub fn mostly_visible(&self) -> bool {
        // While busy, use native visibility without consulting the animation.
        let Ok(s) = self.state.try_borrow() else {
            return unsafe { IsWindowVisible(self.hwnd).as_bool() };
        };
        unsafe { crate::morph::can_morph(IsWindowVisible(self.hwnd).as_bool(), s.slide_value()) }
    }

    /// Slides the dock in as the pointer would, and keeps it in, for captures.
    pub fn capture_reveal(&mut self) {
        self.update(Some("capture_reveal"), move |s| {
            s.held = true;
            s.reveal();
        });
    }

    pub fn capture_slide(&mut self) {
        self.update(None, move |s| {
            let to = if s.slide_to > 0.5 { 0.0 } else { 1.0 };
            s.revealed = to < 0.5;
            if !s.revealed {
                s.radio_worker.hide();
            }
            unsafe {
                let _ = ShowWindow(s.hwnd, SW_SHOWNOACTIVATE);
            }
            s.start_slide(to);
        });
    }

    pub fn animating(&self) -> bool {
        // While a handler holds the state, assume so: the frame is applied once it lets go.
        self.state
            .try_borrow()
            .map(|s| {
                s.slide.is_some()
                    || s.hover_tick.is_some()
                    || s.gliding()
                    || s.glass_fading()
                    || s.attention_pulse
                    || s.flyout_reveal.active()
                    || s.windows_reveal.active()
                    || s.tip_reveal.active()
                    || s.swipe_settle.is_some()
                    || s.lift.as_ref().is_some_and(|lift| !lift.level.done(Instant::now()))
            })
            .unwrap_or(true)
    }

    pub fn frame(&mut self) {
        self.update(Some("frame"), move |s| {
            let now = crate::frame::shown_at();
            if crate::flicker_log::ON && now < s.motion_sample {
                let back = (s.motion_sample - now).as_micros() as i32;
                crate::flicker_log::note(crate::flicker_log::Event::ClockBack, [back, 0, 0, 0, 0]);
            }
            s.motion_sample = now;
            if s.slide.is_some() {
                s.step_slide();
            }
            if s.hover_tick.is_some() {
                s.step_hover(now);
            }
            if s.attention_pulse {
                s.step_attention(now);
            }
            if s.swipe_settle.is_some() {
                s.step_swipe(now);
            }
            if s.lift.is_some() {
                s.step_lift(now);
            }
            s.step_glass(now);
            s.step_reveals(now);
            // Last: it paints, so nothing above needs a second drawing.
            if s.gliding() {
                s.step_glide(now);
            }
        });
    }

    /// Pauses placement without hiding the shared surface.
    pub fn suspend(&mut self) -> RECT {
        crate::flicker_log::note(crate::flicker_log::Event::Suspend, [0; 5]);
        self.update(Some("suspend"), move |s| {
            s.retract();
            s.finish_glide();
            let mut rect = RECT::default();
            unsafe {
                let _ = GetWindowRect(s.hwnd, &mut rect);
                if !IsWindowVisible(s.hwnd).as_bool() {
                    let width = rect.right - rect.left;
                    let height = rect.bottom - rect.top;
                    let layout_scale = s.layout_scale();
                    let travel = (logic::margin(s.margin, layout_scale) * s.dpi as f32 / 96.0).round() as i32;
                    match s.edge {
                        logic::Edge::Bottom => {
                            rect.top = s.top + height + travel;
                            rect.bottom = rect.top + height;
                        }
                        logic::Edge::Left => {
                            rect.left = s.left - width - travel;
                            rect.right = rect.left + width;
                        }
                        logic::Edge::Right => {
                            rect.left = s.left + width + travel;
                            rect.right = rect.left + width;
                        }
                    }
                }
                let _ = KillTimer(Some(s.hwnd), POLL_TIMER);
            }
            s.listen(false);
            s.suspended = true;
            rect
        })
        // While busy, return the current native rectangle; placement catches up after the menu.
        .unwrap_or_else(|| self.native_rect())
    }

    pub fn resume(&mut self) {
        crate::flicker_log::note(crate::flicker_log::Event::Resume, [0; 5]);
        self.update(Some("resume"), move |s| {
            s.suspended = false;
            s.surface_rect = None;
            s.revealed = true;
            s.visible = true;
            s.away = 0;
            s.anchor_reveal_screen();
            s.stop_slide();
            // The icons are back at rest, whether or not `refresh` lays out again.
            s.publish_rects();
            s.refresh();
            if s.locked {
                // Locked while the launcher closed: slide away as a lock does.
                s.revealed = false;
                s.radio_worker.hide();
                s.start_slide(1.0);
                s.start_poll(QUIET_POLL_MS);
            } else {
                s.start_poll(POLL_MS);
            }
        });
    }

    /// Where the launcher's window is while the dock is part of it. `settled`
    /// once it stops moving, which is when other apps are told.
    pub fn surface_rect(&mut self, rect: RECT, settled: bool) {
        self.update(Some("surface_rect"), move |s| {
            s.surface_rect = Some(rect);
            if settled {
                s.publish_rects();
            }
        });
    }

    pub fn resting_rect(&self) -> RECT {
        // Current window geometry is the best available rectangle while busy.
        let Ok(s) = self.state.try_borrow() else {
            return self.native_rect();
        };
        s.resting_rect()
    }

    pub(crate) fn plugin_failures(&self) -> std::collections::BTreeMap<crate::plugins::Id, crate::plugins::Status> {
        self.state
            .try_borrow()
            .map(|s| s.plugins.failures())
            .unwrap_or_default()
    }

    pub(crate) fn plugin_tiles(&self) -> Vec<crate::plugins::TileEntry> {
        self.state.try_borrow().map(|s| s.plugins.tiles()).unwrap_or_default()
    }

    pub(crate) fn plugin_icon(
        &self,
        plugin: crate::plugins::Id,
        id: u16,
    ) -> Option<std::sync::Arc<crate::plugins::Bitmap>> {
        self.state
            .try_borrow()
            .ok()
            .and_then(|s| s.plugins.icon(plugin, id).cloned())
    }

    pub(crate) fn plugin_tile_activate(
        &self,
        plugin: crate::plugins::Id,
        tile: wisp_plugin_api::TileIndex,
        action: u16,
    ) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.plugins.activate_tile(plugin, tile, action))
    }

    pub(crate) fn plugin_notification_activate(
        &self,
        plugin: crate::plugins::Id,
        generation: u64,
        action: u16,
    ) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.plugins.notification_activate(plugin, generation, action))
    }

    /// Call after index or icon batches.
    pub fn set_apps(&mut self, apps: &[AppEntry], icons: &HashMap<String, Arc<IconPixels>>) {
        // Usually the state is free: update it from the borrowed lists, and
        // copy them only when the change has to wait for a menu to close.
        self.state.drain();
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.apply_apps(apps, icons);
            return;
        }
        let apps = apps.to_vec();
        let icons = icons.clone();
        self.update(Some("set_apps"), move |s| s.apply_apps(&apps, &icons));
    }

    pub fn take_plugins(&mut self) -> crate::plugins::Host {
        let mut state = self.state.borrow_mut();
        let plugins = std::mem::take(&mut state.plugins);
        plugins.retarget(HWND::default());
        plugins
    }

    pub fn restore_plugins(&mut self, plugins: crate::plugins::Host) {
        plugins.retarget(self.hwnd);
        self.update(Some("restore_plugins"), |s| {
            s.plugins = plugins;
            append_plugin_sections(&mut s.order, s.plugins.sections());
            s.sync_plugin_environment();
            s.layout_stale = true;
        });
    }

    /// Delivers a plugin shortcut press to its running companion.
    pub(crate) fn plugin_shortcut(&self, plugin: crate::plugins::Id, shortcut: u8) -> bool {
        self.update(Some("plugin-shortcut"), move |s| s.plugins.shortcut(plugin, shortcut))
            .unwrap_or(false)
    }

    /// Launcher providers among the enabled plugins.
    pub fn launcher_plugins(&self) -> &[crate::plugins::LauncherPlugin] {
        &self.launcher_plugins
    }

    /// Sends a launcher query to one plugin. The plugin host supersedes it.
    pub fn query_launcher(
        &mut self,
        plugin: crate::plugins::Id,
        id: wisp_plugin_api::Number,
        text: wisp_plugin_api::QueryText,
    ) {
        // A reentrant call drops the query; the next keystroke asks again.
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.plugins.query(plugin, id, text);
        }
    }

    /// Opens a launcher result, reusing the activation request and reply.
    pub fn open_launcher_result(&mut self, plugin: crate::plugins::Id, id: wisp_plugin_api::Number, action: u16) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.plugins.open_result(plugin, id, action);
        }
    }

    /// Rows that arrived since the launcher last asked.
    pub fn take_launcher_results(&mut self) -> Vec<(crate::plugins::Id, crate::plugins::LauncherUpdate)> {
        self.state
            .try_borrow_mut()
            .map(|mut state| state.plugins.take_launcher_results())
            .unwrap_or_default()
    }

    pub fn configure(&mut self, config: &DockConfig) {
        let DockConfig {
            presenter,
            tray,
            win_number_keys,
            clock_zones,
            placement,
            mut order,
            plugins,
            plugin_settings,
            launcher,
            size,
            mode,
            search,
            autohide,
            over_fullscreen,
            dodge_windows,
            screen,
            margin,
            edge,
        } = config.clone();
        self.app_icon_size.set(size);
        self.presenter.set(presenter);
        self.set_tray_flyout_presenter(tray);
        self.autohide.set(autohide);
        self.margin.set(margin);
        self.edge.set(edge);
        self.launcher_plugins = launcher;
        self.update(Some("configure"), move |s| {
            s.clock_zones = clock_zones;
            let numbers_changed = s.win_number_keys != win_number_keys;
            if numbers_changed {
                s.win_number_keys = win_number_keys;
                if !win_number_keys {
                    crate::win_key::DOCK_SLOTS.store(0, Ordering::Relaxed);
                }
            }
            let still = mock::on().then(mock::media).flatten();
            let mut plugins = plugins;
            if let Some((id, _)) = &still {
                // The still view stands in for the companion.
                plugins.remove(id.plugin().as_str());
            }
            if crate::plugins::enabled_ids(&plugins).next().is_some() && !crate::plugins::disabled() {
                let bounds = screen.fixed_bounds(autohide);
                let monitor = unsafe {
                    if let Some(bounds) = bounds {
                        MonitorFromRect(&bounds, MONITOR_DEFAULTTOPRIMARY)
                    } else {
                        MonitorFromPoint(cursor_pos().unwrap_or_default(), MONITOR_DEFAULTTOPRIMARY)
                    }
                };
                s.set_plugin_environment(edge, s.plugin_monitor_dpi(monitor));
            }
            let mut plugins_changed = s
                .plugins
                .configure(s.hwnd, &plugins, plugin_settings, crate::util::data_path);
            if let Some((id, view)) = still {
                plugins_changed |= s.plugins.show_still(id, view);
                if let Some((id, view, [mask, color])) = mock::media_status() {
                    s.plugins.still_icon(id.plugin(), 1, &mask);
                    s.plugins.still_icon(id.plugin(), 2, &color);
                    plugins_changed |= s.plugins.show_still(id, view);
                }
            }
            append_plugin_sections(&mut order, s.plugins.sections());
            s.keep_gone_views();
            s.renderer.prune_plugin_assets(&s.plugins);
            if !plugins_changed
                && s.presenter == presenter
                && s.status_placement == placement
                && s.order == order
                && s.app_icon_size == size
                && s.window_list_mode == mode
                && s.search_button == search
                && s.over_fullscreen == over_fullscreen
                && s.autohide == autohide
                && s.dodge_windows == dodge_windows
                && s.screen == screen
                && s.margin == margin
                && s.edge == edge
            {
                if numbers_changed && win_number_keys {
                    s.refresh();
                }
                return;
            }
            if s.edge != edge || s.screen != screen {
                crate::minimize::clear();
            }
            s.finish_press(false);
            s.hide_tip();
            s.hide_windows();
            s.hover = None;
            s.hover_part = None;
            if s.status_placement != placement {
                s.radio_worker.hide();
                s.radios = status::Radios::default();
            }
            if s.presenter != presenter {
                s.presenter = presenter;
                s.window_order = presenter::WindowOrder::default();
                s.button_width = presenter.map_or(0.0, presenter::Labelled::preferred_width);
                s.scroll = 0;
                s.scroll_wheel = 0;
                s.app_motion.clear();
                s.app_exits.clear();
                s.sync_name_hook();
                s.project_buttons();
                s.layout_stale = true;
            }
            s.status_placement = placement;
            s.order = order;
            s.app_icon_size = size;
            s.window_list_mode = mode;
            s.search_button = search;
            s.autohide = autohide;
            s.over_fullscreen = over_fullscreen;
            s.dodge_windows = dodge_windows;
            // Drop the old watch first: dropping it afterwards would clear the
            // new one's target.
            s.dodge_watch = None;
            s.dodge_watch = dodge_windows.then(|| dodge::Watch::new(s.hwnd));
            s.margin = margin;
            if s.edge != edge {
                s.close_flyout();
                let old = tray_positions(&s.tray, &s.inline, s.flyout_icons(), s.flyout_layout());
                s.flyout_columns = logic::FLYOUT_COLUMNS;
                s.flyout_limit = usize::MAX;
                if !edge.vertical() {
                    s.inline = tray::inline_indices(&s.tray).collect();
                    s.hidden = tray::hidden_indices(s.tray.len(), &s.inline);
                }
                let next = tray_positions(&s.tray, &s.inline, &s.hidden, s.flyout_layout());
                s.update_tray_motion(&[], old, &next);
            }
            s.edge = edge;
            s.screen = screen;
            s.resolve_screen();
            s.sync_minimize_target();
            s.away = 0;
            if !autohide && !s.locked && s.visible && !s.suspended && !s.revealed {
                // Setting `revealed` alone would leave the slide hidden.
                s.reveal();
            } else {
                s.refresh();
            }
        });
    }

    pub fn reload_pins(&mut self) {
        self.update(Some("reload_pins"), move |s| {
            s.finish_press(false);
            let pins = load_pins();
            if pins == s.pinned {
                return;
            }
            s.pinned = pins;
            s.migrate_pins();
            s.update_pins();
            s.refresh();
        });
    }

    pub fn refresh(&mut self) {
        self.update(Some("refresh"), move |s| {
            s.sync_minimize_target();
            s.refresh();
        });
    }

    pub fn apply_theme(&mut self, dark: bool, backdrop: Backdrop, tint: Option<Tint>) {
        self.update(Some("apply_theme"), move |s| {
            s.finish_press(false);
            s.apply_material(dark, backdrop, tint);
            s.sync_plugin_environment();
        });
    }

    /// Applies the tray-flyout presenter chosen by the plugin host.
    pub(crate) fn set_tray_flyout_presenter(&self, presenter: TrayFlyoutPresenter) {
        self.update(Some("set_tray_flyout_presenter"), move |s| {
            if s.flyout_presenter == presenter {
                return;
            }
            let reopen = s.flyout_open;
            s.close_flyout();
            s.flyout_presenter = presenter;
            s.flyout_columns = logic::FLYOUT_COLUMNS;
            s.flyout_limit = usize::MAX;
            for transition in s.tray_motion.values_mut() {
                transition.cell = None;
            }
            for exit in &mut s.tray_exits {
                exit.motion.cell = None;
            }
            if reopen {
                s.open_flyout();
            }
        });
    }

    /// Hosts the notification area in the dock while `enabled`, which
    /// should follow the hidden taskbar. Failure leaves icons to Explorer.
    pub fn set_tray(&mut self, enabled: bool) {
        self.update(Some("set_tray"), move |s| {
            s.finish_press(false);
            if enabled == s.tray_host.is_some() {
                return;
            }
            if enabled {
                match TrayHost::start(s.hwnd, WM_TRAY_CHANGED) {
                    Ok(host) => s.tray_host = Some(host),
                    Err(error) => {
                        eprintln!("Dock notification area: {error}");
                        return;
                    }
                }
            } else {
                s.close_flyout();
                s.hide_tip();
                s.tray_host = None;
            }
            s.sync_tray();
        });
    }

    /// Keeps notification icons reaching Wisp after Explorer shows its taskbar.
    pub fn outrank_tray(&self) {
        self.update(Some("outrank_tray"), move |s| {
            if let Some(host) = &s.tray_host {
                host.outrank();
            }
        });
    }

    /// Lets the dock auto-hide: it appears when the pointer reaches the
    /// bottom edge of a screen.
    pub fn show(&mut self) {
        self.update(Some("show"), move |s| {
            if s.visible && !s.suspended {
                return;
            }
            // The launcher sized the shared window. A hidden refresh skips
            // placement, and the overlap watcher could reveal it at that size.
            let restore_bounds = s.suspended && s.autohide;
            s.suspended = false;
            s.visible = true;
            s.prune_attention();
            let active_attention = s.has_revealable_attention(None);
            // A dock that stays visible, or has an active-desktop prompt waiting, comes back in place.
            s.revealed = !s.locked && (!s.autohide || active_attention);
            if s.revealed {
                s.anchor_reveal_screen();
            } else {
                s.radio_worker.hide();
            }
            s.surface_rect = None;
            s.stop_slide();
            if restore_bounds {
                s.place();
            } else if !s.revealed {
                s.sync_minimize_target();
            }
            if active_attention {
                s.scroll_to_attention = true;
            }
            s.start_poll(POLL_MS);
            s.refresh();
        });
    }
    /// Reveals the dock for good, with a fixed hover, so screenshots can show it
    /// without moving the pointer.
    pub fn hold(&mut self, hover: Option<usize>, hover_part: Option<&str>, dpi: Option<u32>) {
        let hover_part = hover_part.map(str::to_owned);
        self.update(Some("hold"), move |s| {
            let hover_part = hover_part.as_deref();
            s.held = true;
            s.held_dpi = dpi;
            s.revealed = true;
            s.hover = hover;
            s.animate_hover();
            s.hover_part = match hover_part {
                Some("volume" | "battery" | "status") => Some(logic::Part::Status),
                // The standalone icons, when the order gives each its own part.
                Some("icon-sound") => Some(logic::Part::Icon(logic::StatusItem::Sound)),
                Some("icon-battery") => Some(logic::Part::Icon(logic::StatusItem::Battery)),
                Some("clock") => Some(logic::Part::Clock),
                Some("chevron") => Some(logic::Part::Chevron),
                // "media0" and "media1" hover the still media view's buttons.
                Some(part) if part.starts_with("media") => part
                    .strip_prefix("media")
                    .and_then(|i| i.parse().ok())
                    .zip(mock::media())
                    .map(|(index, (id, _))| logic::Part::Plugin(id, index)),
                // "plugin:notes@wisp/main#0" hovers a live plugin's first part.
                Some(part) if part.starts_with("plugin:") => {
                    let (key, index) = part.split_once('#').unwrap_or((part, "0"));
                    crate::plugins::SectionKey::parse(key)
                        .zip(index.parse().ok())
                        .map(|(id, index)| logic::Part::Plugin(id, index))
                }
                Some(part) => part
                    .strip_prefix("tray")
                    .and_then(|i| i.parse().ok())
                    .map(logic::Part::Tray),
                _ => None,
            };
            s.held_plugin = s.hover_part.filter(|part| {
                hover_part.is_some_and(|p| p.starts_with("plugin:")) && matches!(part, logic::Part::Plugin(..))
            });
            if mock::on() {
                s.plugins.still_clock = mock::clock_face(hover_part);
            }
            // "flyout" opens the flyout, "flyout2" also hovers its third icon.
            s.held_flyout = hover_part
                .and_then(|part| part.strip_prefix("flyout"))
                .map(|rest| rest.parse().ok());
            // Captures fill the clock card without a config of their own.
            if let Some(zones) = crate::util::perf::hook("WISP_CAPTURE_ZONES") {
                s.clock_zones = zones.split(',').map(str::to_owned).collect();
            }
            s.reveal();
            s.stop_slide();
            s.place();
            if hover_part == Some("desktops") {
                s.show_desktops(desktops::read());
            }
            s.sync_tray();
        });
    }
    /// Whether the dock stays on screen instead of auto-hiding.
    pub fn stays_visible(&self) -> bool {
        !self.autohide.get() && !self.locked.get()
    }

    /// Locks the dock hidden so it won't show up, or unlocks it. While the
    /// launcher has the dock, nothing moves: the launcher stays as it is, and
    /// the dock follows the lock once it is back.
    pub fn set_locked(&mut self, locked: bool) {
        if self.locked.replace(locked) == locked {
            return;
        }
        self.update(Some("set_locked"), move |s| {
            s.locked = locked;
            let active = s.visible && !s.suspended;
            if locked {
                s.listen(false);
                s.edge_previous = None;
                s.edge_held = None;
                s.reveal_at = None;
                s.fullscreen_reveal = None;
                s.attention_pulse = false;
                s.finish_press(false);
                if active && (s.revealed || s.slide.is_some()) {
                    s.close_flyout();
                    s.hide_tip();
                    s.hide_windows();
                    s.hover = None;
                    s.hover_part = None;
                    s.revealed = false;
                    s.radio_worker.hide();
                    s.start_slide(1.0);
                }
                if active {
                    s.set_poll(QUIET_POLL_MS);
                }
            } else if active {
                s.away = 0;
                s.still_polls = 0;
                s.start_poll(POLL_MS);
                if !s.autohide && !fullscreen_foreground() {
                    s.reveal();
                } else if s.dodge_windows {
                    s.update_dodge();
                }
            }
        });
    }

    /// The room a dock that stays visible keeps along its edge of the primary
    /// screen, in DIPs: its thickness and the margins around it.
    pub fn reserved_extent(&self) -> f32 {
        let scale = logic::layout_scale(self.app_icon_size.get());
        let margin = self.margin.get();
        // On the edge, the dock needs no room below it, and none above.
        let cross = self.presenter.get().filter(|_| self.edge.get().vertical()).map_or_else(
            || logic::dock_cross(self.edge.get(), scale),
            |presenter| presenter.preferred_width() * scale,
        );
        cross
            + if margin > 0.0 {
                2.0 * logic::margin(margin, scale)
            } else {
                0.0
            }
    }

    /// Hides the dock until `show`, such as while the launcher is open.
    pub fn hide(&mut self) {
        self.update(Some("hide"), move |s| {
            s.retract();
            s.visible = false;
            s.revealed = false;
            s.listen(false);
            unsafe {
                let _ = KillTimer(Some(s.hwnd), POLL_TIMER);
                let _ = ShowWindow(s.hwnd, SW_HIDE);
            }
        });
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        crate::minimize::clear();
        crate::theme::dock_glass_changed(None);
        EVENT_TARGET.with(|target| target.set(HWND::default()));
        self.desktop_watch = None;
        GLASS_BOUNDS.set(None);
        GLASS_FOREGROUND_NEAR.set(false);
        NEAR_DOCK.with(|near| near.borrow_mut().clear());
        STRIP_SINCE.set(None);
        STRIP_LAST.set(None);
        STRIP_FULL.set(false);
        STRIP_AGAIN.set(false);
        STRIP_EDGE_AGAIN.set(false);
        BLUR_STALE.set(false);
        RECENT_FOREGROUND.with(|recent| recent.borrow_mut().clear());
        if let Ok(mut s) = self.state.try_borrow_mut() {
            if s.win_number_keys {
                crate::win_key::DOCK_SLOTS.store(0, Ordering::Relaxed);
            }
            s.behind_reader.cancel();
            s.finish_press(false);
            s.listen(false);
            s.presenter = None;
            s.hide_windows();
        }
        unsafe {
            DragAcceptFiles(self.hwnd, false);
            if self.shell_hook {
                let _ = DeregisterShellHookWindow(self.hwnd);
            }
            for hook in self.hooks.drain(..) {
                let _ = UnhookWinEvent(hook);
            }
            untrack_foreground();
            // A shared dock's window is the launcher's and outlives it, so
            // every dock timer must stop here.
            for timer in REFRESH_TIMER..=LAST_TIMER {
                let _ = KillTimer(Some(self.hwnd), timer);
            }
            // Remove the pointer before synchronous destruction can reenter the wndproc.
            for hwnd in self.popups.iter().copied().chain(std::iter::once(self.hwnd)) {
                if !hwnd.is_invalid() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
            }
            // Destroys the owned flyout, tooltip and window list too.
            if self.shared {
                for hwnd in &self.popups {
                    let _ = DestroyWindow(*hwnd);
                }
            } else {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

impl State {
    /// Where the dock rests, in physical pixels, whatever edge it sits on.
    fn resting_rect(&self) -> RECT {
        let (along, cross) = (self.along_px(), self.cross_px());
        let (width, height) = if self.edge.vertical() {
            (cross, along)
        } else {
            (along, cross)
        };
        RECT {
            left: self.left,
            top: self.top,
            right: self.left + width,
            bottom: self.top + height,
        }
    }

    /// Physical pixels per DIP on the dock's screen.
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    /// How much larger or smaller than its default size the row is drawn,
    /// from the app icon size.
    fn layout_scale(&self) -> f32 {
        logic::layout_scale(self.app_icon_size)
    }

    /// The bounds and work area of the screen the dock's window is on.
    fn window_monitor_info(&self) -> Option<MONITORINFO> {
        monitor_info(unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) })
    }

    /// Paint directly: UpdateWindow would reenter a wndproc whose state is borrowed.
    fn paint_now(&mut self) {
        if self.suspended {
            // A shared dock's window is the open launcher's: let it paint.
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            return;
        }
        match self.paint(None) {
            Ok(()) => unsafe {
                let _ = ValidateRect(Some(self.hwnd), None);
            },
            Err(error) => {
                eprintln!("Dock redraw: {error}");
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
            }
        }
    }

    /// Brings the motion clock up to now. The last frame was drawn for a
    /// refresh that may still be ahead, and nothing may move back from there.
    fn sample_motion(&mut self) -> Instant {
        self.motion_sample = self.motion_sample.max(Instant::now());
        self.motion_sample
    }

    fn request_motion_tick(&mut self) {
        self.sample_motion();
        if self.hover_tick.is_none() {
            self.hover_tick = Some(self.motion_sample);
            self.request_frame();
        }
    }

    fn stop_hover_tick(&mut self) {
        self.hover_tick = None;
    }

    /// Keeps the labelled buttons that just closed, to fade them out.
    fn keep_closed_buttons(&mut self, items: &[Item], buttons: &[presenter::Button]) {
        let now = self.sample_motion();
        self.app_exits.retain(|exit| exit.motion.value(now).2);
        let shown = buttons.iter().enumerate().skip(self.scroll).take(self.capacity);
        for (index, old) in shown.filter_map(|(at, _)| Some((at, presenter::ButtonView::at(items, Some(buttons), at)?)))
        {
            let key = old.key();
            if (0..self.buttons.len()).any(|at| self.button(at).is_some_and(|new| new.key() == key)) {
                continue;
            }
            self.app_exits.push(AppExit {
                app: old.item.app.clone(),
                key: old.item.key.clone(),
                exe_icon: old.item.exe_icon.clone(),
                button: Some((key, old.title().to_owned())),
                motion: motion::Motion::departing(index as f32, 1.0, now),
            });
        }
    }

    fn update_app_motion(&mut self, old: &[Item]) {
        if !self.animations_enabled
            || old
                .iter()
                .map(|item| &item.key)
                .eq(self.items.iter().map(|item| &item.key))
        {
            return;
        }
        let now = self.sample_motion();
        let mut prior: HashMap<_, _> = old
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let (position, opacity, _) = self
                    .app_motion
                    .get(&item.key)
                    .map_or((index as f32, 1.0, false), |transition| transition.value(now));
                (item.key.as_deref(), (position, opacity))
            })
            .collect();
        self.app_exits.retain(|exit| {
            let (position, opacity, active) = exit.motion.value(now);
            if let Some(item) = self.items.iter().find(|item| item.key == exit.key) {
                if active {
                    prior.insert(item.key.as_deref(), (position, opacity));
                }
                false
            } else {
                active
            }
        });
        self.app_motion.clear();
        for (index, item) in self.items.iter().enumerate() {
            let target = index as f32;
            let (from, opacity) = prior.remove(&item.key.as_deref()).unwrap_or((target, 0.0));
            if from != target || opacity < 1.0 {
                self.app_motion
                    .insert(item.key.clone(), motion::Motion::arriving(from, target, opacity, now));
            }
        }
        for item in old {
            if let Some((position, opacity)) = prior.remove(&item.key.as_deref()) {
                self.app_exits.push(AppExit {
                    app: item.app.clone(),
                    key: item.key.clone(),
                    exe_icon: item.exe_icon.clone(),
                    button: None,
                    motion: motion::Motion::departing(position, opacity, now),
                });
            }
        }
        if !self.app_motion.is_empty() || !self.app_exits.is_empty() {
            self.request_motion_tick();
        }
    }

    fn update_tray_motion(
        &mut self,
        old: &[tray::Shown],
        old_positions: HashMap<tray_host::Key, TrayPosition>,
        new_positions: &HashMap<tray_host::Key, TrayPosition>,
    ) {
        if !self.animations_enabled || &old_positions == new_positions {
            return;
        }
        let now = self.sample_motion();
        let mut prior: HashMap<_, _> = old_positions
            .into_iter()
            .map(|(key, position)| {
                let (position, opacity) = self.tray_motion.get(&key).map_or((position, 1.0), |transition| {
                    (
                        transition.position(now).unwrap_or(position),
                        transition.fade.value(now).1,
                    )
                });
                (key, (position, opacity))
            })
            .collect();
        self.tray_exits.retain(|exit| {
            let active = exit.motion.fade.value(now).2;
            let key = exit.shown.icon.key();
            if active
                && new_positions.contains_key(&key)
                && let Some(position) = exit.motion.position(now)
            {
                prior.insert(key, (position, exit.motion.fade.value(now).1));
            }
            active && !new_positions.contains_key(&key)
        });
        self.tray_motion.clear();
        for (&key, &to) in new_positions {
            let (from, opacity) = prior
                .get(&key)
                .copied()
                .filter(|(from, _)| std::mem::discriminant(from) == std::mem::discriminant(&to))
                .unwrap_or((to, 0.0));
            if from != to || opacity < 1.0 {
                let fade = motion::Motion::arriving(0.0, 0.0, opacity, now);
                self.tray_motion.insert(key, TrayMotion::between(from, to, fade));
            }
        }
        for shown in old {
            let key = shown.icon.key();
            if !new_positions.contains_key(&key)
                && let Some(&(position, opacity)) = prior.get(&key)
            {
                let fade = motion::Motion::departing(0.0, opacity, now);
                self.tray_exits.push(TrayExit {
                    shown: shown.clone(),
                    motion: TrayMotion::between(position, position, fade),
                });
            }
        }
        if !self.tray_motion.is_empty() || !self.tray_exits.is_empty() {
            self.request_motion_tick();
        }
    }

    fn step_collection_motion(&mut self) -> bool {
        let now = self.motion_sample;
        self.app_motion.retain(|_, motion| motion.value(now).2);
        self.app_exits.retain(|exit| exit.motion.value(now).2);
        let flyout_size = self.flyout_open.then(|| self.flyout_size());
        self.tray_motion.retain(|_, motion| motion.fade.value(now).2);
        self.tray_exits.retain(|exit| exit.motion.fade.value(now).2);
        if flyout_size.is_some_and(|size| size != self.flyout_size()) {
            if self.hidden.is_empty() && self.flyout_size() == (0.0, 0.0) {
                self.close_flyout();
                self.place();
            } else {
                self.layout_flyout();
                self.publish_rects();
            }
        }
        !self.app_motion.is_empty()
            || !self.app_exits.is_empty()
            || !self.tray_motion.is_empty()
            || !self.tray_exits.is_empty()
    }

    fn paint(&mut self, rt: Option<&windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget>) -> Result<()> {
        let _span = crate::util::perf::Span::new("dock_paint");
        let (log_started, gliding) = (crate::flicker_log::ticks(), self.glide.is_some());
        let hwnd = self.hwnd;
        let now = self.motion_sample;
        let metrics = self.row_metrics();
        let separate = self.presenter.is_some();
        // A cover follows the pointer while its card is pressed, then settles.
        let swipe = self
            .press
            .as_ref()
            .and_then(|press| {
                press
                    .swipe
                    .filter(|drag| drag.active)
                    .map(|drag| (drag.id, drag.offset))
            })
            .or_else(|| {
                self.swipe_settle
                    .as_ref()
                    .map(|settle| (settle.id, settle.offset.value(now)))
            })
            .filter(|_| self.animations_enabled);
        let State {
            renderer,
            order,
            plugins,
            items,
            buttons,
            app_motion,
            app_exits,
            shown,
            leaving,
            left_row,
            card_fades,
            icons,
            apps,
            shield,
            attention,
            animations_enabled,
            palette,
            leak,
            dpi,
            hover_levels,
            app_icon_size,
            scroll,
            status,
            radios,
            hover_part,
            hover_part_level,
            tray,
            tray_motion,
            tray_exits,
            inline,
            flyout_open,
            lift,
            ..
        } = self;
        let lift = lift.as_ref().map(|lift| (&lift.id, lift.level.value(now)));
        let frame = &render::Frame {
            now,
            layout: logic::RowLayout {
                order,
                plugins: plugins.sections(),
                shown: shown.as_ref(),
                ..metrics
            },
            plugins,
            edge: self.edge,
            dpi: *dpi,
            palette,
            leak: (!leak.is_none()).then_some(&*leak),
            items,
            buttons: separate.then_some(buttons.as_slice()),
            app_motion,
            app_exits,
            icons,
            apps,
            shield,
            attention,
            animations_enabled: *animations_enabled,
            hover_levels,
            app_icon_size: *app_icon_size,
            layout_scale: logic::layout_scale(*app_icon_size),
            scroll: *scroll,
            status,
            radios,
            hover_part: *hover_part,
            hover_part_level: *hover_part_level,
            tray,
            tray_motion,
            tray_exits,
            inline,
            flyout_open: *flyout_open,
            swipe,
            lift,
            leaving,
            left_row: *left_row,
            card_fades,
        };
        let on_launcher = rt.is_some();
        let result = match rt {
            Some(rt) => renderer.draw_on(rt, frame),
            None => renderer.draw(hwnd, frame),
        };
        if crate::flicker_log::ON {
            let mut client = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut client);
            }
            crate::flicker_log::note(
                crate::flicker_log::Event::DockPaint,
                [
                    crate::flicker_log::micros_since(log_started),
                    client.right,
                    client.bottom,
                    i32::from(on_launcher),
                    i32::from(gliding),
                ],
            );
        }
        result
    }

    fn apply_material(&mut self, dark: bool, backdrop: Backdrop, tint: Option<Tint>) {
        if self.slide.is_some() {
            self.deferred_material = Some((dark, backdrop, tint));
            return;
        }
        let key = crate::theme::MaterialKey::new(dark, backdrop, tint);
        if self.material == Some(key) {
            return;
        }
        self.material = Some(key);
        self.backdrop = backdrop;
        self.tint = tint;
        self.dark = dark;
        self.glass_fade = None;
        self.glass_paused = false;
        self.base_palette = crate::theme::apply_backdrop(self.hwnd, dark, backdrop, true, tint);
        self.dusk = false;
        self.palette = self.fitted_palette();
        self.dusk = !dark && self.palette.text.r > 0.5;
        self.leak = self.fitted_leak();
        if !self.leak_enabled() {
            self.set_leak_poll(false);
        }
        self.sync_glass_reads();
        crate::theme::dock_glass_changed(Some((key, self.palette)));
        // Popups over the dock (flyouts, tooltips, window lists) wear the same color.
        for hwnd in [self.flyout, self.tip, self.windows] {
            crate::theme::apply_backdrop(hwnd, dark, backdrop, true, tint);
        }
        // Each is drawn in the old palette until it paints again.
        for hwnd in [self.hwnd, self.flyout, self.tip, self.windows] {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    /// Rereads whether Windows animates. When that turned off, every
    /// animation under way ends where it was heading.
    fn sync_animations(&mut self) {
        let enabled = !crate::motion::reduced();
        let previous = std::mem::replace(&mut self.animations_enabled, enabled);
        if previous == enabled {
            return;
        }
        if !enabled {
            self.stop_hover_tick();
            self.finish_glass_fade();
            self.finish_glide();
            self.attention_pulse = false;
            self.app_motion.clear();
            self.app_exits.clear();
            self.tray_motion.clear();
            self.tray_exits.clear();
            let now = Instant::now();
            // Every reveal jumps to where it was heading.
            let closing = self.flyout_reveal.hiding();
            self.flyout_reveal.snap();
            if closing {
                self.finish_close_flyout();
            } else if self.flyout_open {
                self.flyout_reveal.apply(self.flyout, self.dpi, now);
            }
            let closing = self.windows_reveal.hiding();
            self.windows_reveal.snap();
            if closing {
                self.hide_windows();
            } else if !self.thumbnails.is_empty() {
                self.windows_reveal.apply(self.windows, self.dpi, now);
            }
            let closing = self.tip_reveal.hiding();
            self.tip_reveal.snap();
            if closing {
                unsafe {
                    let _ = ShowWindow(self.tip, SW_HIDE);
                }
                self.tip_reveal.reset(self.tip);
            } else {
                self.tip_reveal.apply(self.tip, self.dpi, now);
            }
            self.animate_hover();
            if self.visible && !self.suspended {
                // With animations off, this moves the dock there at once.
                self.start_slide(if self.revealed { 0.0 } else { 1.0 });
            } else {
                // The window is hidden, or the open launcher's: `show` and
                // `resume` place it.
                self.stop_slide();
            }
        }
        self.refresh_card_anim();
    }

    fn refresh(&mut self) {
        if self.dragging() {
            return;
        }
        let visible = self.visible && !self.suspended;
        let attention_changed = visible && self.prune_attention();
        let hidden = visible && !self.revealed && self.slide.is_none() && !self.held;
        if hidden {
            unsafe {
                if IsWindowVisible(self.hwnd).as_bool() {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }
        // Hidden docks normally skip the scan and catch up on reveal. Dock
        // shortcuts also use the app list while the surface is hidden.
        let draw = visible && !hidden;
        if draw || self.win_number_keys {
            self.refresh_items(draw, attention_changed);
        }
    }

    fn refresh_items(&mut self, draw: bool, mut attention_changed: bool) {
        // A window-change refresh may skip layout and redraw when nothing it shows changed.
        let may_skip = draw && self.layout_unchanged_ok && !self.layout_stale;
        // A capture's mock dock shows its own apps and none of this PC's windows.
        let windows = if mock::on() { Vec::new() } else { open_windows::list() };
        RECENT_FOREGROUND.with(|recent| {
            recent
                .borrow_mut()
                .retain_live(|hwnd| unsafe { IsWindow(Some(HWND(hwnd as _))) }.as_bool());
        });
        let now = Instant::now();
        let foreground = unsafe { GetForegroundWindow() }.0 as isize;
        let pins = pins_key(&self.pinned);
        if pins != self.matched_pins {
            self.matched_pins = pins;
            self.app_matches.clear();
        }
        self.window_ids
            .retain(|hwnd, _| windows.iter().any(|w| w.hwnd == *hwnd));
        let mut items: Vec<Item> = Vec::new();
        for window in windows {
            let (app, is_uac) = if open_windows::is_uac_window(window.hwnd, &window.exe) {
                if !open_windows::is_attention_satisfied(foreground, window.hwnd)
                    && self.attention.flash(window.hwnd, None, now)
                {
                    attention_changed = true;
                    self.scroll_to_attention = true;
                }
                let name = if window.title.trim().is_empty() {
                    "User Account Control".into()
                } else {
                    window.title.clone()
                };
                (Cow::Owned(bare_app(String::new(), name, None)), true)
            } else {
                let aumid = match self.cached_window_id(&window, now) {
                    Some(id) => id.aumid.clone(),
                    None => {
                        let aumid = read_window_aumid(&window);
                        self.window_ids.insert(
                            window.hwnd,
                            WindowId {
                                exe: window.exe.clone(),
                                aumid: aumid.clone(),
                                read: now,
                            },
                        );
                        aumid
                    }
                };
                let (pinned, apps, owner) = (&self.pinned, &self.apps, self.owner);
                let unlisted_ids = &mut self.unlisted_ids;
                let matched = self
                    .app_matches
                    .entry((window.exe.clone(), aumid.clone()))
                    .or_insert_with(|| {
                        // A new web app's window can open before the app list
                        // names its app: ask for the list again, once per ID.
                        if let Some(id) = aumid.as_deref()
                            && !apps.is_empty()
                            && !apps.iter().any(|app| app.id.eq_ignore_ascii_case(id))
                            && unlisted_ids.insert(id.to_ascii_lowercase())
                        {
                            unsafe {
                                let _ = PostMessageW(Some(owner), WM_DOCK_RESCAN, WPARAM(0), LPARAM(0));
                            }
                        }
                        logic::match_app(pinned, &window.exe, aumid.as_deref())
                            .or_else(|| logic::match_app(apps, &window.exe, aumid.as_deref()))
                            .cloned()
                    });
                // Most windows join an app already in the row: copy the
                // match only for the first window of each app.
                match matched {
                    Some(app) => (Cow::Borrowed(&*app), false),
                    None => {
                        let Some(id) = logic::window_slot_id(&window.exe, aumid.as_deref()) else {
                            continue;
                        };
                        (
                            Cow::Owned(bare_app(
                                id.to_owned(),
                                open_windows::program_name(&window.exe).into(),
                                (!window.exe.is_empty()).then(|| window.exe.clone()),
                            )),
                            false,
                        )
                    }
                }
            };
            let item = if let Some(index) = items
                .iter()
                .position(|item| item.is_uac == is_uac && item.app.id.eq_ignore_ascii_case(&app.id))
            {
                if is_uac && !window.title.trim().is_empty() {
                    items[index].app.name = window.title.clone();
                }
                &mut items[index]
            } else {
                items.push(Item::new(app.into_owned(), is_uac));
                items.last_mut().unwrap()
            };
            item.z_order.push(window.hwnd);
            item.windows.push(window);
        }
        if mock::on() {
            for (app, window) in mock::running(&self.apps) {
                let mut item = Item::new(app, false);
                item.z_order.push(window.hwnd);
                item.windows.push(window);
                items.push(item);
            }
        }
        // A slot may now belong to another app, or contain different windows.
        let old_items = std::mem::take(&mut self.items);
        let old_buttons = std::mem::take(&mut self.buttons);
        self.items = logic::stable_order(&old_items, items, |old, new| old.key == new.key);
        // Preserve first-seen window order for labelled buttons and preview
        // columns. The live z-order was collected separately for activation.
        if self.presenter.is_some() || self.window_list_mode == WindowListMode::Thumbnails {
            for item in &mut self.items {
                let old = old_items.iter().find(|old| old.key == item.key);
                if self.presenter.is_some() {
                    self.window_order
                        .sort_new(old.map_or(&[], |old| old.windows.as_slice()), &mut item.windows);
                }
                if let Some(old) = old {
                    item.windows = logic::stable_order(&old.windows, std::mem::take(&mut item.windows), |old, new| {
                        old.hwnd == new.hwnd
                    });
                }
            }
        }
        self.order_pins();
        if !draw {
            // The dock keeps its old length until it is laid out again.
            self.layout_stale = true;
            if !same_apps_and_windows(&old_items, &self.items) {
                self.sync_minimize_target();
            }
            return;
        }
        let scroll = self.scroll;
        let separate = self.presenter.is_some();
        let old_button = |slot: usize| {
            presenter::ButtonView::at(
                &old_items,
                separate.then_some(old_buttons.as_slice()),
                slot.checked_sub(1)? + scroll,
            )
        };
        let previous = self.windows_slot.and_then(old_button);
        if self.presenter.is_none() {
            self.update_app_motion(&old_items);
        } else if let Some(slot) = self.hover.filter(|&slot| slot != 0)
            && !old_button(slot).zip(self.button_at(slot)).is_some_and(|(old, new)| {
                old.item.key == new.item.key
                    && old.window.map(|window| window.hwnd) == new.window.map(|window| window.hwnd)
            })
        {
            self.hover = None;
            self.hover_levels.clear();
        }
        if attention_changed {
            unsafe {
                if IsWindowVisible(self.windows).as_bool() {
                    let _ = InvalidateRect(Some(self.windows), None, false);
                }
            }
        }
        if let Some(slot) = self.windows_slot
            && self.button_at(slot).is_none_or(|button| {
                !self.show_button_windows(button)
                    || previous.is_none_or(|old| {
                        old.item.key != button.item.key
                            || old.item.app.name != button.item.app.name
                            || old.window.map(|window| window.hwnd) != button.window.map(|window| window.hwnd)
                            || (self.window_list_mode != WindowListMode::Thumbnails
                                && (old.windows().len() != button.windows().len()
                                    || old
                                        .windows()
                                        .iter()
                                        .any(|old| !button.windows().iter().any(|new| old.hwnd == new.hwnd))))
                    })
            })
        {
            self.hide_windows();
        }
        if separate && self.animations_enabled {
            self.keep_closed_buttons(&old_items, &old_buttons);
        }
        let status = status::read(self.status_placement);
        let unchanged = may_skip && same_apps_and_windows(&old_items, &self.items) && status == self.status;
        let active_changed = self.presenter.is_some() && {
            let foreground = open_windows::root_owner(unsafe { GetForegroundWindow() }.0 as isize);
            std::mem::replace(&mut self.labelled_foreground, foreground) != foreground
        };
        let labels_changed = self.presenter.is_some()
            && old_items.iter().zip(&self.items).any(|(old, new)| {
                old.app.name != new.app.name
                    || old
                        .windows
                        .iter()
                        .zip(&new.windows)
                        .any(|(old, new)| old.title != new.title)
            });
        self.status = status;
        let old_scroll = self.scroll;
        if !unchanged || self.attention_scroll_ready() {
            self.place();
        }
        let scrolled = self.scroll != old_scroll;
        if self.suspended {
            return;
        }
        // Placement can move a pointer-following dock to another monitor.
        FOREGROUND_FULLSCREEN.with(|cell| cell.set(sample_fullscreen_foreground(self.hwnd)));
        self.update_dodge();
        let fullscreen = fullscreen_foreground();
        self.set_fullscreen(fullscreen);
        if !self.fullscreen {
            self.refresh_window_titles();
        }
        if self.fullscreen && !self.revealed_over_fullscreen() {
            self.retract();
            self.revealed = false;
        }
        unsafe {
            let was_shown = IsWindowVisible(self.hwnd).as_bool();
            let shown = self.visible
                && (self.revealed || self.slide.is_some())
                && (!self.fullscreen || self.revealed_over_fullscreen());
            if shown && attention_changed {
                self.attention_pulse = self.animations_enabled && self.attention.animating(now);
                if self.attention_pulse {
                    self.request_frame();
                }
            } else if !shown {
                self.attention_pulse = false;
            }
            let _ = ShowWindow(self.hwnd, if shown { SW_SHOWNOACTIVATE } else { SW_HIDE });
            self.sync_glass_reads();
            if unchanged && !labels_changed && !active_changed && !attention_changed && !scrolled && shown && was_shown
            {
                // Nothing to draw: the same apps, windows and status.
            } else if shown && !was_shown {
                // Layout no longer reorders the dock; come back above other
                // topmost windows only when it appears.
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                self.paint_now();
            } else {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    /// Works out the screen the dock stays on, after a setting or display
    /// change, and shares it with the launcher and the dock's other threads.
    fn resolve_screen(&mut self) {
        self.fixed = self.screen.fixed_bounds(self.autohide);
        if let Ok(mut screen) = SCREEN.lock() {
            *screen = (self.fixed, self.screen != ScreenChoice::Pointer);
        }
    }

    /// Ends whatever the dock is doing for the user, before it goes out of
    /// sight: a press, the flyout, the tooltip, the window list, a slide and
    /// the radio reads.
    fn retract(&mut self) {
        self.finish_press(false);
        self.close_flyout();
        self.hide_tip();
        self.hide_windows();
        self.hover_warmth.clear();
        self.stop_slide();
        self.pause_glass();
        self.attention_pulse = false;
        self.radio_worker.hide();
        self.edge_previous = None;
        self.edge_held = None;
        self.reveal_at = None;
    }

    fn apply_apps(&mut self, apps: &[AppEntry], icons: &HashMap<String, Arc<IconPixels>>) {
        let mut changed = self.apps != apps;
        if changed {
            self.apps = apps.to_vec();
            self.app_matches.clear();
            self.migrate_pins();
            self.refresh_flyout_labels();
        }
        for (id, pixels) in icons {
            if !self.icons.contains_key(id) {
                self.icons.insert(id.clone(), pixels.clone());
                changed = true;
            }
        }
        if mock::on() && self.tray.is_empty() {
            self.sync_tray();
        }
        if changed {
            self.refresh();
        }
    }

    fn order_pins(&mut self) {
        if self.pinned.is_empty() {
            self.items.retain(|item| !item.windows.is_empty());
        } else {
            let running = std::mem::take(&mut self.items)
                .into_iter()
                .filter(|item| !item.windows.is_empty())
                .collect();
            self.items = logic::pinned_first(
                self.pinned.iter().map(|pin| Item::new(pin.clone(), false)),
                running,
                |a, b| a.key == b.key,
            );
        }
        self.project_buttons();
        if self.win_number_keys {
            crate::win_key::DOCK_SLOTS.store(self.items.len(), Ordering::Relaxed);
        }
    }

    /// Moves pins made from a Store app's exe to the app's ID, once the index knows it.
    fn migrate_pins(&mut self) {
        if logic::migrate_packaged_pins(&mut self.pinned, &self.apps) {
            self.save_pins();
        }
    }

    fn update_pins(&mut self) {
        self.hide_windows();
        self.hide_tip();
        self.hover = None;
        self.order_pins();
        self.place();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn anchor_reveal_screen(&mut self) {
        if self.autohide && self.fixed.is_none() && self.reveal_at.is_none() {
            self.reveal_at = cursor_pos();
        }
    }

    fn reveal_target_monitor(&self, cursor: Option<POINT>) -> HMONITOR {
        unsafe {
            if self.dragging() {
                MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTOPRIMARY)
            } else if let Some(fixed) = self.fixed {
                MonitorFromRect(&fixed, MONITOR_DEFAULTTOPRIMARY)
            } else if self.autohide {
                let point = self
                    .reveal_at
                    .filter(|_| self.revealed)
                    .or(cursor)
                    .unwrap_or_else(|| cursor_pos().unwrap_or_default());
                MonitorFromPoint(point, MONITOR_DEFAULTTOPRIMARY)
            } else {
                MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
            }
        }
    }

    fn attention_blocked_by_fullscreen(&self, cursor: Option<POINT>) -> bool {
        if self.revealed {
            return fullscreen_foreground();
        }
        is_fullscreen_on_monitor(self.reveal_target_monitor(cursor), self.hwnd)
    }

    fn cached_window_id(&self, window: &Window, now: Instant) -> Option<&WindowId> {
        self.window_ids
            .get(&window.hwnd)
            .filter(|id| id.exe == window.exe && now.duration_since(id.read) < WINDOW_ID_TTL)
    }

    fn window_has_slot(&self, hwnd: isize) -> bool {
        open_windows::dock_window(hwnd).is_some_and(|window| {
            if !window.exe.is_empty() || open_windows::is_uac_window(hwnd, &window.exe) {
                return true;
            }
            let aumid = match self.cached_window_id(&window, Instant::now()) {
                Some(id) => id.aumid.clone(),
                None => read_window_aumid(&window),
            };
            logic::window_slot_id(&window.exe, aumid.as_deref()).is_some()
        })
    }

    fn can_paint_dock(&self) -> bool {
        self.visible
            && !self.suspended
            && (self.revealed || self.slide.is_some())
            && (!self.fullscreen || self.revealed_over_fullscreen())
    }

    fn on_uac_shown(&mut self, raw_hwnd: isize) {
        let foreground = unsafe { GetForegroundWindow() }.0 as isize;
        if raw_hwnd == 0
            || open_windows::is_attention_satisfied(foreground, raw_hwnd)
            || !open_windows::is_visible_uncloaked_window(raw_hwnd)
            || !open_windows::is_uac_hwnd(raw_hwnd)
        {
            return;
        }
        let target = open_windows::root_owner(raw_hwnd);
        if target == 0
            || target == self.hwnd.0 as isize
            || target == self.owner.0 as isize
            || open_windows::is_attention_satisfied(foreground, target)
            || !self.window_has_slot(target)
        {
            return;
        }
        if self.attention.flash(target, Some(raw_hwnd), Instant::now()) {
            self.scroll_to_attention = true;
            self.reveal_for_attention(target);
        }
    }

    fn on_shell_hook(&mut self, wp: WPARAM, lp: LPARAM) {
        let raw_hwnd = lp.0;
        match wp.0 {
            HSHELL_WINDOWDESTROYED => {
                if self.presenter.is_some() {
                    self.window_order.closed(raw_hwnd);
                }
                if raw_hwnd != 0 && self.attention.remove_window(raw_hwnd) {
                    self.attention_cleared();
                }
            }
            HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED => {
                if raw_hwnd != 0 {
                    self.clear_attention(raw_hwnd);
                }
                let foreground = unsafe { GetForegroundWindow() }.0 as isize;
                if foreground != 0 {
                    self.clear_attention(foreground);
                }
            }
            HSHELL_WINDOWCREATED => {
                if self.presenter.is_some() {
                    self.window_order.opened(raw_hwnd);
                }
                self.on_uac_shown(raw_hwnd);
            }
            HSHELL_FLASH => {
                let foreground = unsafe { GetForegroundWindow() }.0 as isize;
                let target = open_windows::root_owner(raw_hwnd);
                if target == 0
                    || target == self.hwnd.0 as isize
                    || target == self.owner.0 as isize
                    || open_windows::is_attention_satisfied(foreground, raw_hwnd)
                    || open_windows::is_attention_satisfied(foreground, target)
                    || !self.window_has_slot(target)
                {
                    return;
                }
                let source = (raw_hwnd != target).then_some(raw_hwnd);
                if self.attention.flash(target, source, Instant::now()) {
                    self.scroll_to_attention = true;
                    self.reveal_for_attention(target);
                }
            }
            _ => {}
        }
    }

    fn row_layout(&self) -> logic::RowLayout<'_> {
        logic::RowLayout {
            order: &self.order,
            plugins: self.plugins.sections(),
            ..self.row_metrics()
        }
    }

    /// The row as it shows now, on its way to a new layout or at rest.
    fn shown_row(&self) -> logic::RowLayout<'_> {
        logic::RowLayout {
            shown: self.shown.as_ref(),
            ..self.row_layout()
        }
    }

    fn row_metrics(&self) -> logic::RowLayout<'static> {
        logic::RowLayout {
            launcher: self.search_button,
            button_width: self.presenter.map(|presenter| {
                if self.edge.vertical() {
                    presenter.preferred_width()
                } else {
                    self.button_width
                }
            }),
            icon_only: self.icon_only(self.scroll),
            apps: logic::AppLayout {
                count: self.count(),
                pinned: self.pinned_buttons().saturating_sub(self.scroll).min(self.count()),
                edge: self.edge,
            },
            order: &[],
            plugins: &[],
            plugin_budget: self.plugin_budget,
            status: self.status_placement,
            percent_width: self.percent_width,
            edge: self.edge,
            shown: None,
            tray: self.has_tray().then_some(logic::TrayLayout {
                inline: self.inline.len(),
                overflow: !self.hidden.is_empty() || self.flyout_open,
            }),
        }
    }

    fn count(&self) -> usize {
        self.button_count().saturating_sub(self.scroll).min(self.capacity)
    }

    fn project_buttons(&mut self) {
        if self.presenter.is_some() {
            presenter::Button::project(&self.items, &mut self.buttons);
        } else {
            self.buttons.clear();
        }
    }

    fn button_count(&self) -> usize {
        if self.presenter.is_some() {
            self.buttons.len()
        } else {
            self.items.len()
        }
    }

    /// Bits for visible buttons (from index 1) that show only an icon.
    fn icon_only(&self, scroll: usize) -> u64 {
        if self.presenter.is_none() {
            return 0;
        }
        let pins = self.pinned_buttons();
        self.buttons[..pins]
            .iter()
            .enumerate()
            .skip(scroll)
            .take(63)
            .filter(|(_, button)| button.icon_only())
            .fold(0, |mask, (index, _)| mask | 1 << (index - scroll + 1))
    }

    fn pinned_buttons(&self) -> usize {
        if self.presenter.is_some() {
            self.buttons.partition_point(|button| button.app < self.pinned.len())
        } else {
            self.pinned.len()
        }
    }

    fn button(&self, index: usize) -> Option<presenter::ButtonView<'_>> {
        presenter::ButtonView::at(&self.items, self.presenter.map(|_| self.buttons.as_slice()), index)
    }

    fn button_at(&self, slot: usize) -> Option<presenter::ButtonView<'_>> {
        self.button(slot.checked_sub(1)? + self.scroll)
    }

    fn show_button_windows(&self, button: presenter::ButtonView<'_>) -> bool {
        if button.window.is_some() && self.window_list_mode == WindowListMode::Multiple {
            true
        } else {
            logic::show_window_list(self.window_list_mode, button.windows().len())
        }
    }

    /// While a virtual desktop switch runs, its animation would hide a slide.
    fn switching_desktops(&self) -> bool {
        self.dodge_watch.as_ref().and_then(dodge::Watch::switching).is_some()
    }

    /// Slides the dock in once no window covers it. True when it revealed.
    fn update_dodge(&mut self) -> bool {
        if !self.dodge_windows || self.suspended || !self.visible || self.locked {
            return false;
        }
        if !self.revealed {
            // The switcher's end brings a foreground event. The slow check is
            // for one that got lost.
            let wait = if is_switcher(unsafe { GetForegroundWindow() }) {
                Some(1000)
            } else {
                let left = self.dodge_watch.as_ref().and_then(dodge::Watch::switching);
                left.map(|left| left.as_millis() as u32 + 1)
            };
            if let Some(wait) = wait
                && unsafe { SetTimer(Some(self.hwnd), DODGE_TIMER, wait, None) } != 0
            {
                // Let the next event shorten the wait.
                dodge::ready();
                self.overlapped = true;
                return false;
            }
        }
        let rect = self.resting_rect();
        self.overlapped = self.dodge_watch.as_ref().is_some_and(|watch| watch.overlaps(rect));
        if !self.overlapped && !self.revealed && !fullscreen_foreground() {
            self.slide_from_edge();
            self.revealed = true;
            self.away = 0;
            self.start_slide(0.0);
            // A full-screen window hides the dock where it rests.
            self.move_to_slide(self.slide_value());
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            return true;
        }
        false
    }

    fn revealed_over_fullscreen(&self) -> bool {
        let foreground = unsafe { GetForegroundWindow() };
        self.fullscreen_reveal == Some(foreground)
    }

    fn set_fullscreen(&mut self, fullscreen: bool) {
        if !fullscreen {
            self.fullscreen_reveal = None;
        }
        self.fullscreen = fullscreen;
    }

    /// The pointer moved while resting near the edge: follow it with the fast poll.
    fn wake(&mut self) {
        if self.locked {
            self.listen(false);
            return;
        }
        if self.listening {
            self.listen(false);
            self.still_polls = 0;
            self.start_poll(NEAR_POLL_MS);
        }
    }

    /// Shows the dock, or reverses an outgoing slide at its current position.
    fn reveal(&mut self) {
        if self.locked {
            return;
        }
        let hidden = self.slide_from_edge();
        self.revealed = true;
        if hidden && !self.attention.is_empty() {
            self.scroll_to_attention = true;
        }
        self.update_status();
        self.away = 0;
        self.start_slide(0.0);
        self.refresh();
    }

    /// Asks the owner for an animation frame. It looks for animations between
    /// messages of its own loop only, so one begun inside a menu's loop would
    /// wait for the menu to close.
    fn request_frame(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.owner), WM_APP_FRAME, WPARAM(0), LPARAM(0));
        }
    }

    fn animate_hover(&mut self) {
        if !self.animations_enabled {
            self.snap_hover();
            return;
        }
        if self.hover_tick.is_none() {
            self.hover_tick = Some(Instant::now());
            self.request_frame();
        }
    }

    /// Ends every hover at its goal, for reduced motion.
    fn snap_hover(&mut self) {
        self.hover_levels
            .resize_with(self.button_count() + 1, || crate::motion::Tween::rest(0.0));
        for (index, level) in self.hover_levels.iter_mut().enumerate() {
            level.jump(if self.hover == Some(index) { 1.0 } else { 0.0 });
        }
        self.hover_part_level
            .jump(if self.hover_part.is_some() { 1.0 } else { 0.0 });
        self.stop_hover_tick();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn step_hover(&mut self, now: Instant) {
        self.hover_tick = Some(now);
        self.hover_levels
            .resize_with(self.button_count() + 1, || crate::motion::Tween::rest(0.0));
        let mut moving = false;
        for (index, level) in self.hover_levels.iter_mut().enumerate() {
            let goal = if self.hover == Some(index) { 1.0 } else { 0.0 };
            retarget_hover(level, now, goal);
            moving |= !level.done(now);
        }
        let part_goal = if self.hover_part.is_some() { 1.0 } else { 0.0 };
        retarget_hover(&mut self.hover_part_level, now, part_goal);
        moving |= !self.hover_part_level.done(now);
        let publish_list = self.flyout_open
            && self.flyout_presenter.is_list()
            && (self.flyout_reveal.active() || !self.tray_motion.is_empty());
        // The last step takes the motion away, and still has to be drawn.
        let flyout_moves = self.flyout_open && !(self.tray_motion.is_empty() && self.tray_exits.is_empty());
        moving |= self.step_collection_motion();
        if publish_list {
            self.publish_rects();
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            if flyout_moves {
                let _ = InvalidateRect(Some(self.flyout), None, false);
            }
        }
        if !moving {
            self.stop_hover_tick();
        }
    }

    /// The dock's extent along its own direction, in physical pixels: its
    /// width across the bottom, its height down a side.
    fn along_px(&self) -> i32 {
        if self.edge.vertical() {
            let scale = self.scale();
            (self.row_layout().width(self.layout_scale()) * scale).ceil() as i32
        } else {
            self.width
        }
    }

    /// The dock's extent across its own direction: the bar's height at the
    /// bottom, the column's width down a side.
    fn cross_px(&self) -> i32 {
        let scale = self.scale();
        (self.row_layout().cross(self.layout_scale()) * scale).round() as i32
    }

    /// The same capacity and rounding for placement and a prospective edge hold.
    fn dimensions(&self, available_px: i32, dpi: u32, scroll: usize) -> (usize, usize, i32, i32, usize, f32) {
        let scale = dpi as f32 / 96.0;
        let layout_scale = self.layout_scale();
        let cross = (self.row_layout().cross(layout_scale) * scale).round() as i32;
        let available = available_px as f32 / scale - 8.0 * layout_scale;
        if self.edge.vertical() {
            let row = self.fit_side(
                available,
                layout_scale,
                &self.tray,
                tray::inline_indices(&self.tray).count(),
                scroll,
            );
            let capacity = row.apps.count;
            let scroll = scroll.min(self.button_count() - capacity);
            let along = (row.width(layout_scale) * scale).ceil() as i32;
            return (
                capacity,
                scroll,
                along,
                cross,
                row.tray.map_or(0, |tray| tray.inline),
                self.button_width,
            );
        }

        let mut fixed = self.row_layout();
        fixed.apps = logic::AppLayout {
            count: 1,
            pinned: 0,
            edge: self.edge,
        };
        fixed = fixed.with_plugin_budget(available, layout_scale);
        let slot_along = fixed.button_step(1, layout_scale);
        let count = self.button_count();
        let pins = self.pinned_buttons();
        let available = available - fixed.width(layout_scale) + slot_along
            - if pins > 0 && count > pins {
                logic::separator_width(layout_scale)
            } else {
                0.0
            };
        let (capacity, width) = self.presenter.map_or_else(
            || (((available / slot_along) as usize).max(1), 0.0),
            |presenter| {
                // Scrolled-off pins take no room.
                let icons = self
                    .buttons
                    .iter()
                    .skip(scroll)
                    .filter(|button| button.icon_only())
                    .count();
                presenter.fit(count, icons, slot_along / layout_scale, available / layout_scale)
            },
        );
        let scroll = scroll.min(count.saturating_sub(capacity));
        let mut row = self.row_layout();
        row.plugin_budget = fixed.plugin_budget;
        row.button_width = self.presenter.map(|_| width);
        row.icon_only = self.icon_only(scroll);
        row.apps.count = count.saturating_sub(scroll).min(capacity);
        row.apps.pinned = pins.saturating_sub(scroll).min(row.apps.count);
        let along = (row.width(layout_scale) * scale).ceil() as i32;
        (capacity, scroll, along, cross, self.inline.len(), width)
    }

    fn fit_side(
        &self,
        available: f32,
        scale: f32,
        shown: &[tray::Shown],
        inline: usize,
        scroll: usize,
    ) -> logic::RowLayout<'_> {
        let mut row = self.row_layout();
        row.apps.count = self.button_count();
        row.apps.pinned = self.pinned_buttons().min(row.apps.count);
        row.tray = self.has_tray().then_some(logic::TrayLayout {
            inline,
            overflow: inline < shown.len() || self.flyout_open,
        });
        row.with_plugin_budget(available, scale)
            .fit_side(available, scale, scroll)
    }

    fn dock_rect(&self, bounds: RECT, along: i32, cross: i32, margin: i32) -> RECT {
        if self.edge == logic::Edge::Bottom {
            let left = bounds.left + (bounds.right - bounds.left - along) / 2;
            let bottom = bounds.bottom - margin;
            return RECT {
                left,
                top: bottom - cross,
                right: left + along,
                bottom,
            };
        }
        let strip = space::reserved_rect(self.edge, bounds).unwrap_or(bounds);
        let left = if self.edge == logic::Edge::Left {
            strip.left + margin
        } else {
            strip.right - cross - margin
        };
        let top = bounds.top + (bounds.bottom - bounds.top - along) / 2;
        RECT {
            left,
            top,
            right: left + cross,
            bottom: top + along,
        }
    }

    /// Updates the dock's resting target even when it is hidden
    /// or the launcher owns the shared surface.
    fn sync_minimize_target(&self) {
        unsafe {
            let monitor = if let Some(fixed) = self.fixed {
                MonitorFromRect(&fixed, MONITOR_DEFAULTTOPRIMARY)
            } else if self.monitor_bounds != RECT::default() {
                MonitorFromRect(&self.monitor_bounds, MONITOR_DEFAULTTOPRIMARY)
            } else {
                MonitorFromPoint(cursor_pos().unwrap_or_default(), MONITOR_DEFAULTTOPRIMARY)
            };
            let Some(info) = monitor_info(monitor) else {
                crate::minimize::clear();
                return;
            };
            let (mut dpi, mut dpi_y) = (self.dpi, self.dpi);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
            let dpi = self.held_dpi.unwrap_or(dpi).max(96);
            let bounds = info.rcMonitor;
            let available = if self.edge.vertical() {
                bounds.bottom - bounds.top
            } else {
                bounds.right - bounds.left
            };
            let (capacity, scroll, along, cross, inline, width) = self.dimensions(available, dpi, self.scroll);
            let mut row = self.row_layout();
            if !self.edge.vertical() {
                row.button_width = self.presenter.map(|_| width);
                row.icon_only = self.icon_only(scroll);
            }
            row.apps.count = self.button_count().saturating_sub(scroll).min(capacity);
            row.apps.pinned = self.pinned_buttons().saturating_sub(scroll).min(row.apps.count);
            if self.edge.vertical()
                && let Some(tray) = &mut row.tray
            {
                tray.inline = inline;
                tray.overflow = inline < self.tray.len() || self.flyout_open;
            }
            let layout_scale = self.layout_scale();
            let room = available as f32 * 96.0 / dpi as f32 - 8.0 * layout_scale;
            row = row.with_plugin_budget(room, layout_scale);
            let margin = (logic::margin(self.margin, self.layout_scale()) * dpi as f32 / 96.0).round() as i32;
            self.publish_minimize_target(monitor, self.dock_rect(bounds, along, cross, margin), dpi, scroll, row);
        }
    }

    fn publish_minimize_target(&self, monitor: HMONITOR, dock: RECT, dpi: u32, scroll: usize, row: logic::RowLayout) {
        let scale = self.layout_scale();
        let band = if self.edge.vertical() && self.presenter.is_none() {
            logic::dock_cross(self.edge, scale)
        } else {
            row.button_step(1, scale)
        };
        let Some(band) = crate::minimize::target_rect(self.edge, dock, logic::icon_pixels(dpi, band)) else {
            crate::minimize::clear();
            return;
        };
        let icons = (0..row.apps.count)
            .filter_map(|index| Some((index + 1, self.button(index + scroll)?)))
            .filter(|(_, button)| !button.windows().is_empty())
            .flat_map(|(slot, button)| {
                let rect = crate::minimize::icon_rect(row, dock, dpi, slot, self.app_icon_size);
                button.windows().iter().map(move |window| (window.hwnd, rect))
            })
            .collect();
        crate::minimize::set(monitor, band, icons);
    }

    /// Scrolling and dragging within a group can change the visible apps without placing the dock.
    fn publish_scrolled_minimize_target(&self) {
        let monitor = unsafe { MonitorFromRect(&self.monitor_bounds, MONITOR_DEFAULTTOPRIMARY) };
        self.publish_minimize_target(monitor, self.resting_rect(), self.dpi, self.scroll, self.row_layout());
    }

    /// The palette with its fill thick enough for what is behind the dock.
    fn fitted_palette(&self) -> Palette {
        self.material.map_or(self.base_palette, |material| {
            crate::theme::fitted(&self.base_palette, &self.behind, material, self.dusk)
        })
    }

    fn leak_enabled(&self) -> bool {
        self.material.is_some_and(|key| key.adaptive_glass() && key.5 != 0) && crate::theme::contrast_mode() == "auto"
    }

    /// The light of a bright window just past the dock's edge. The renderer
    /// softens it under pale text, along with the glass's own fade.
    fn fitted_leak(&self) -> crate::theme::Leak {
        if self.leak_enabled() {
            self.leak_read
        } else {
            crate::theme::Leak::default()
        }
    }

    /// Fits the palette again, fading to it while the dock shows.
    fn refit(&mut self, backdrop_changed: bool) {
        let shown = self.visible && !self.suspended && unsafe { IsWindowVisible(self.hwnd).as_bool() };
        // Measured against where a running fade is headed, so a reading that
        // changes nothing visible neither restarts it nor starts another.
        let (palette, leak) = self
            .glass_fade
            .as_ref()
            .map_or((self.palette, self.leak), |fade| *fade.to());
        let fitted = if backdrop_changed {
            self.fitted_palette()
        } else {
            palette
        };
        let fitted = if fitted.close_to(&palette) { palette } else { fitted };
        let light = self.fitted_leak();
        let target = (
            fitted,
            if light.differs(&leak) || light.is_none() != leak.is_none() {
                light
            } else {
                leak
            },
        );
        if target == (palette, leak) {
            self.resume_glass();
            return;
        }
        if target.0 != palette {
            self.dusk = !self.dark && target.0.text.r > 0.5;
            crate::theme::dock_glass_changed(self.material.map(|key| (key, target.0)));
        }
        self.glass_paused = false;
        if shown && self.animations_enabled {
            self.fade_glass(target);
        } else {
            self.glass_fade = None;
            self.show_glass(target.0, target.1);
        }
    }

    fn fade_glass(&mut self, target: (Palette, crate::theme::Leak)) {
        self.glass_fade = Some(crate::theme::Fade::new((self.palette, self.leak), target));
        self.request_frame();
    }

    /// Whether the glass's fade needs frames: it waits while the dock moves or is away.
    fn glass_fading(&self) -> bool {
        self.glass_fade.is_some()
            && !self.glass_paused
            && self.slide.is_none()
            && self.glide.is_none()
            && !self.suspended
            && self.revealed
    }

    fn step_glass(&mut self, now: Instant) {
        if !self.glass_fading() {
            return;
        }
        let _span = crate::util::perf::Span::new("dock_step_glass");
        let Some(fade) = &self.glass_fade else {
            return;
        };
        let ((palette, leak), done) = fade.at(now);
        self.show_glass(palette, leak);
        if done {
            self.glass_fade = None;
        }
    }

    fn finish_glass_fade(&mut self) {
        if let Some(fade) = self.glass_fade.take() {
            let (palette, leak) = *fade.to();
            self.show_glass(palette, leak);
        }
    }

    fn show_glass(&mut self, palette: Palette, leak: crate::theme::Leak) {
        let old = std::mem::replace(&mut self.palette, palette);
        let old_leak = std::mem::replace(&mut self.leak, leak);
        unsafe {
            if (old != palette || old_leak != leak)
                && self.visible
                && !self.suspended
                && IsWindowVisible(self.hwnd).as_bool()
            {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            if old == palette {
                return;
            }
            let glass = palette.glass_colors_changed(&old);
            let changed = crate::theme::visible_color_changed;
            for hwnd in [self.flyout, self.tip, self.windows] {
                if !IsWindowVisible(hwnd).as_bool() {
                    continue;
                }
                let selected = changed(old.row_selected, palette.row_selected);
                let text = changed(old.text, palette.text);
                let changed = if hwnd == self.flyout {
                    self.flyout_hover.is_some() && selected || text && self.flyout_presenter.is_list()
                } else if hwnd == self.windows {
                    text || selected || changed(old.warning, palette.warning)
                } else {
                    text || self.card.is_some()
                        && (selected
                            || changed(old.subtext, palette.subtext)
                            || changed(old.accent, palette.accent)
                            || changed(old.divider, palette.divider)
                            || changed(old.background_solid, palette.background_solid))
                };
                if glass || changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }

    fn pause_glass(&mut self) {
        crate::flicker_log::note(
            crate::flicker_log::Event::GlassPause,
            [i32::from(self.glass_fade.is_some()), 0, 0, 0, 0],
        );
        self.stop_glass_reads();
        self.behind_reader.cancel();
        if self.glass_fade.is_some() {
            self.glass_paused = true;
        }
    }

    fn resume_glass(&mut self) {
        if !std::mem::take(&mut self.glass_paused) {
            return;
        }
        crate::flicker_log::note(crate::flicker_log::Event::GlassResume, [0; 5]);
        if let Some(fade) = self.glass_fade.take() {
            let (palette, leak) = *fade.to();
            if self.animations_enabled {
                self.fade_glass((palette, leak));
            } else {
                self.show_glass(palette, leak);
            }
        }
    }

    fn sync_glass_reads(&mut self) {
        if self.slide.is_none()
            && !self.suspended
            && let Some((dark, backdrop, tint)) = self.deferred_material.take()
        {
            self.apply_material(dark, backdrop, tint);
        }
        if crate::theme::contrast_mode() != "auto"
            || !self.visible
            || !self.revealed
            || self.suspended
            || self.slide.is_some()
            || self.glide.is_some()
            || !unsafe { IsWindowVisible(self.hwnd).as_bool() }
        {
            if GLASS_BOUNDS.get().is_some() {
                self.stop_glass_reads();
                self.behind_reader.cancel();
            }
            return;
        }
        let dock = self.resting_rect();
        let screen = self.monitor_bounds;
        let band = self
            .leak_enabled()
            .then(|| edge_band(dock, screen, self.edge, self.dpi))
            .flatten();
        let bounds = GlassBounds {
            dock,
            screen,
            band,
            dpi: self.dpi,
        };
        let previous = GLASS_BOUNDS.replace(Some(bounds));
        if previous != Some(bounds) {
            if previous.is_some() {
                self.behind_reader.cancel();
            }
            self.set_leak_poll(false);
            note_near_dock(bounds);
            schedule_strip();
        }
    }

    fn stop_glass_reads(&mut self) {
        GLASS_BOUNDS.set(None);
        GLASS_FOREGROUND_NEAR.set(false);
        STRIP_SINCE.set(None);
        STRIP_LAST.set(None);
        STRIP_FULL.set(false);
        STRIP_AGAIN.set(false);
        STRIP_EDGE_AGAIN.set(false);
        self.desktop_glass_pending = false;
        BLUR_STALE.set(false);
        self.set_leak_poll(false);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), STRIP_TIMER);
            let _ = KillTimer(Some(self.hwnd), DESKTOP_GLASS_TIMER);
        }
    }

    fn set_leak_poll(&mut self, poll: bool) {
        if self.leak_poll == poll {
            return;
        }
        self.leak_poll_ms = LEAK_POLL_MS;
        self.leak_poll = unsafe {
            if poll {
                SetTimer(Some(self.hwnd), LEAK_TIMER, LEAK_POLL_MS, None) != 0
            } else {
                let _ = KillTimer(Some(self.hwnd), LEAK_TIMER);
                false
            }
        };
    }

    /// Polls again soon after the light changed, and ever more slowly,
    /// down to `LEAK_POLL_MAX_MS`, while it holds: a window that sits still
    /// near the dock costs a screen read every two seconds, not two a second.
    fn pace_leak_poll(&mut self, changed: bool) {
        if !self.leak_poll {
            return;
        }
        let next = if changed {
            LEAK_POLL_MS
        } else {
            (self.leak_poll_ms * 2).min(LEAK_POLL_MAX_MS)
        };
        if next != self.leak_poll_ms {
            self.leak_poll_ms = next;
            unsafe {
                SetTimer(Some(self.hwnd), LEAK_TIMER, next, None);
            }
        }
    }

    fn desktop_glass_changed(&mut self) {
        if GLASS_BOUNDS.get().is_none() {
            return;
        }
        self.behind_reader.cancel();
        self.set_leak_poll(false);
        BLUR_STALE.set(true);
        self.desktop_glass_pending =
            unsafe { SetTimer(Some(self.hwnd), DESKTOP_GLASS_TIMER, STRIP_DESKTOP_MS, None) != 0 };
    }

    fn read_desktop_glass(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), DESKTOP_GLASS_TIMER);
        }
        if std::mem::take(&mut self.desktop_glass_pending)
            && let Some(bounds) = GLASS_BOUNDS.get()
        {
            note_near_dock(bounds);
            self.read_strip(true, true, false, true);
        }
    }

    fn strip_elapsed(&mut self) {
        let _span = crate::util::perf::Span::new("dock_strip_elapsed");
        let pending = STRIP_SINCE.replace(None).is_some();
        let moving = STRIP_LAST
            .replace(None)
            .is_some_and(|last| last.elapsed() < Duration::from_millis(STRIP_MS as u64 / 2));
        let settled = STRIP_AGAIN.replace(false);
        let full = STRIP_FULL.replace(false);
        let edge_again = STRIP_EDGE_AGAIN.replace(false);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), STRIP_TIMER);
        }
        if !self.desktop_glass_pending && (pending || settled) && GLASS_BOUNDS.get().is_some() {
            self.read_strip(
                settled,
                full,
                moving,
                !settled || edge_again || self.behind_reader.busy(),
            );
        }
    }

    /// Reads a thin ring around the dock, where the same backdrop is visible.
    fn read_strip(&mut self, settled: bool, full: bool, moving: bool, read_edge: bool) {
        let Some(bounds) = GLASS_BOUNDS.get() else { return };
        if self.own_popup_out() {
            self.set_leak_poll(false);
            return;
        }
        if !settled && (moving || BLUR_STALE.get()) {
            let again = unsafe { SetTimer(Some(self.hwnd), STRIP_TIMER, STRIP_AGAIN_MS, None) != 0 };
            STRIP_AGAIN.set(again);
            STRIP_FULL.set(again && full);
            STRIP_EDGE_AGAIN.set(again && moving);
        }
        // Windows can keep an old window in the blur until it is refreshed.
        if settled && BLUR_STALE.replace(false) {
            crate::theme::refresh_blur(self.hwnd, self.backdrop, &self.palette);
        }
        // During a drag keep the light following the window. Fit the full
        // ring after it settles, when the Windows blur can catch up too.
        let read = GlassRead {
            fill: full && !moving,
            edge: read_edge,
        };
        self.read_glass(bounds, read);
    }

    fn read_glass(&mut self, bounds: GlassBounds, read: GlassRead) {
        let (ring, edge) = read.plan(bounds);
        if read.edge && edge.is_none() {
            self.set_leak_poll(false);
            if !self.leak_read.is_none() || self.glass_paused {
                self.leak_read = crate::theme::Leak::default();
                self.refit(false);
            }
        }
        if ring.iter().any(Option::is_some) || edge.is_some() {
            self.behind_reader.read_all(ring, edge, self.hwnd, WM_DOCK_BEHIND);
        }
    }

    /// A stationary window can change its content without a window event.
    fn poll_leak(&mut self) {
        let _span = crate::util::perf::Span::new("dock_poll_leak");
        if !self.leak_poll {
            return;
        }
        let Some(bounds) = GLASS_BOUNDS.get().filter(|bounds| bounds.band.is_some()) else {
            self.set_leak_poll(false);
            return;
        };
        if self.own_popup_out() {
            self.set_leak_poll(false);
            return;
        }
        if !self.desktop_glass_pending
            && STRIP_SINCE.get().is_none()
            && !STRIP_AGAIN.get()
            && !self.behind_reader.busy()
        {
            self.read_glass(
                bounds,
                GlassRead {
                    fill: false,
                    edge: true,
                },
            );
        }
    }

    /// Whether one of the dock's own popups shows beside it.
    fn own_popup_out(&self) -> bool {
        self.flyout_open
            || [self.tip, self.windows]
                .iter()
                .any(|&hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
    }

    /// Fits the fill to the latest reading of the screen behind the dock.
    fn take_behind(&mut self) {
        let _span = crate::util::perf::Span::new("dock_take_behind");
        let Some((behind, edge)) = self.behind_reader.take_with_edge() else {
            return;
        };
        if self.slide.is_some() || self.glide.is_some() || self.suspended || self.own_popup_out() {
            self.set_leak_poll(false);
            return;
        }
        let backdrop_changed = behind.is_some_and(|behind| {
            if self.behind == behind {
                self.behind_reader.recycle(behind);
                return false;
            }
            crate::util::perf::event("sample_behind");
            self.behind_reader.recycle(std::mem::replace(&mut self.behind, behind));
            true
        });
        let leak_changed = edge.is_some_and(|light| {
            self.set_leak_poll(light.covered && GLASS_BOUNDS.get().is_some_and(|bounds| bounds.band.is_some()));
            let old = std::mem::replace(&mut self.leak_read, light.leak);
            let changed = old != light.leak;
            self.pace_leak_poll(changed);
            changed
        });
        if backdrop_changed || leak_changed || self.glass_paused && edge.is_some() {
            self.refit(backdrop_changed);
        }
    }

    fn place(&mut self) {
        let previous = (self.dpi, self.left, self.top, self.width, self.scroll, self.capacity);
        if self.suspended {
            self.sync_minimize_target();
            return;
        }
        self.layout_stale = false;
        match self.renderer.percent_width(self.layout_scale()) {
            Ok(width) => self.percent_width = width,
            Err(error) => eprintln!("Dock percentage width: {error}"),
        }
        unsafe {
            // The dock appears on its chosen screen, or on the screen whose
            // edge the pointer touched.
            let monitor = self.reveal_target_monitor(None);
            let Some(info) = monitor_info(monitor) else {
                return;
            };
            self.monitor_bounds = info.rcMonitor;
            // Move first, then query the window's new monitor DPI. Skipped on the
            // same monitor, where the jump would show.
            if MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL) != monitor {
                // Move near the target edge first, so the new monitor's DPI is
                // read from a window that already sits on it.
                let (pre_x, pre_y) = match self.edge {
                    logic::Edge::Bottom => (info.rcMonitor.left, info.rcMonitor.bottom - 60),
                    logic::Edge::Left => (
                        info.rcMonitor.left,
                        info.rcMonitor.top + (info.rcMonitor.bottom - info.rcMonitor.top - 60) / 2,
                    ),
                    logic::Edge::Right => (
                        info.rcMonitor.right - 60,
                        info.rcMonitor.top + (info.rcMonitor.bottom - info.rcMonitor.top - 60) / 2,
                    ),
                };
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    pre_x,
                    pre_y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW,
                );
            }
            self.dpi = self.held_dpi.unwrap_or_else(|| GetDpiForWindow(self.hwnd)).max(96);
            if self.dpi != previous.0 {
                self.sync_plugin_environment();
            }
            let scale = self.scale();
            // Notification icons are rendered for the DPI they are shown at.
            let size = tray::icon_size(self.dpi);
            if self
                .tray
                .iter()
                .any(|shown| shown.pixels.as_ref().is_some_and(|p| p.width != size as u32))
            {
                let icons = std::mem::take(&mut self.tray)
                    .into_iter()
                    .map(|shown| shown.icon)
                    .collect();
                (self.tray, self.inline, self.hidden) = tray::update(&[], icons, size);
                self.tray_motion.clear();
                self.tray_exits.clear();
            }
            let size = logic::icon_pixels(self.dpi, self.app_icon_size);
            self.artwork.drain();
            for item in &self.items {
                let source = if item.is_uac {
                    artwork::Source::Shield
                } else {
                    artwork::Source::ShellPath(
                        item.app
                            .shortcut_file()
                            .map(str::to_owned)
                            .or_else(|| item.app.path.clone())
                            .unwrap_or_else(|| format!("shell:AppsFolder\\{}", item.app.id)),
                    )
                };
                if let Some(pixels) = self.artwork.request(self.hwnd, source, size) {
                    if item.is_uac {
                        self.shield = Some(pixels);
                    } else {
                        self.icons.insert(item.app.id.clone(), pixels);
                    }
                }
            }
            let layout_scale = self.layout_scale();
            let monitor_height = info.rcMonitor.bottom - info.rcMonitor.top;
            let monitor_width = info.rcMonitor.right - info.rcMonitor.left;
            let available = if self.edge.vertical() {
                monitor_height
            } else {
                monitor_width
            };
            let room = available as f32 / scale - 8.0 * layout_scale;
            let mut row = self.row_layout();
            row.apps.count = self.items.len().max(usize::from(!self.edge.vertical()));
            row.apps.pinned = 0;
            self.plugin_budget = row.with_plugin_budget(room, layout_scale).plugin_budget;
            let dimensions = |offset| self.dimensions(available, self.dpi, offset);
            let (mut capacity, mut scroll, mut along, mut cross, mut inline, mut width) = dimensions(self.scroll);
            if self.attention_scroll_ready() {
                let foreground = GetForegroundWindow().0 as isize;
                let windows = (0..self.button_count()).flat_map(|slot| {
                    self.button(slot)
                        .into_iter()
                        .flat_map(move |button| button.windows().iter().map(move |window| (slot, window.hwnd)))
                });
                if let Some(target) = self
                    .attention
                    .newest_slot(windows, |hwnd| open_windows::is_attention_satisfied(foreground, hwnd))
                {
                    let next_scroll = if self.edge.vertical() {
                        logic::scroll_side_into_view(scroll, capacity, target, |offset| {
                            let (count, start, ..) = dimensions(offset);
                            (start, count)
                        })
                    } else {
                        logic::scroll_into_view(scroll, capacity, target, self.button_count())
                    };
                    if next_scroll != scroll {
                        (capacity, scroll, along, cross, inline, width) = dimensions(next_scroll);
                    }
                }
                self.scroll_to_attention = false;
            }
            self.capacity = capacity;
            self.scroll = scroll;
            self.button_width = width;
            if self.edge.vertical() && inline != self.inline.len() {
                let old = tray_positions(&self.tray, &self.inline, self.flyout_icons(), self.flyout_layout());
                self.inline = tray::inline_indices(&self.tray).take(inline).collect();
                self.hidden = tray::hidden_indices(self.tray.len(), &self.inline);
                let next = tray_positions(&self.tray, &self.inline, self.flyout_icons(), self.flyout_layout());
                self.update_tray_motion(&[], old, &next);
                self.flyout_hover = None;
                if matches!(self.hover_part, Some(logic::Part::Tray(_))) {
                    self.hover_part = None;
                }
                self.hide_tip();
            }
            self.slide_off_edge = match self.edge {
                logic::Edge::Bottom => true,
                logic::Edge::Left | logic::Edge::Right => {
                    let top = info.rcMonitor.top + (monitor_height - along) / 2;
                    !has_monitor_across_side_edge(self.edge, info.rcMonitor, top, along)
                }
            };
            let margin_px = (logic::margin(self.margin, layout_scale) * scale).round() as i32;
            // One axis carries the row, the other is the dock's thickness.
            // The thickness is what slides off the edge when it hides.
            let dock = self.dock_rect(info.rcMonitor, along, cross, margin_px);
            let window_width = dock.right - dock.left;
            self.left = dock.left;
            self.top = dock.top;
            self.width = window_width;
            self.publish_minimize_target(monitor, dock, self.dpi, self.scroll, self.row_layout());
            self.lay_out(monitor, along);
            let shown = self.shown_rect();
            let (window_width, window_height) = (shown.right - shown.left, shown.bottom - shown.top);
            let (slide_x, slide_y) = self.slid_origin(self.slide_value());
            let mut old = RECT::default();
            let known = GetWindowRect(self.hwnd, &mut old).is_ok();
            let resized = !known || old.right - old.left != window_width || old.bottom - old.top != window_height;
            let flags = SWP_NOACTIVATE | SWP_NOZORDER | if resized { SWP_NOCOPYBITS } else { SWP_NOSIZE };
            if resized || old.left != slide_x || old.top != slide_y {
                let _ = SetWindowPos(self.hwnd, None, slide_x, slide_y, window_width, window_height, flags);
                crate::flicker_log::note(
                    crate::flicker_log::Event::Place,
                    [slide_x, slide_y, window_width, window_height, i32::from(resized)],
                );
            }
            if resized {
                self.paint_now();
            }
        }
        if previous != (self.dpi, self.left, self.top, self.width, self.scroll, self.capacity) {
            self.hide_windows();
        }
        // The chevron and icons move whenever the dock's width changes.
        if self.flyout_open {
            self.layout_flyout();
        }
        if unsafe { IsWindowVisible(self.tip) }.as_bool() {
            self.show_tip();
        }
        self.sync_glass_reads();
        self.publish_rects();
    }

    fn part_position(&self, row: logic::RowLayout, part: logic::Part, scale: f32) -> Option<(f32, f32)> {
        let left = row.part_left(part, scale)?;
        let logic::Part::Tray(position) = part else {
            return Some((left, 1.0));
        };
        let transition = self
            .inline
            .get(position)
            .and_then(|&index| self.tray_motion.get(&self.tray[index].icon.key()))
            .and_then(|motion| motion.inline);
        Some(motion::inline_slot(
            left,
            position,
            row.edge,
            scale,
            transition,
            self.motion_sample,
        ))
    }

    /// A part's animated rectangle on screen, in physical pixels.
    fn part_rect(&self, part: logic::Part) -> Option<RECT> {
        let scale = self.layout_scale();
        let row = self.shown_row();
        let (left, _) = self.part_position(row, part, scale)?;
        let cross = row.part_cross(part, scale);
        Some(self.span_rect(left, row.part_along(part, scale), row.cross_left(cross, scale), cross))
    }

    fn item_position(&self, row: logic::RowLayout, slot: usize, scale: f32) -> (f32, f32) {
        let transition = self.item_at(slot).and_then(|item| self.app_motion.get(&item.key));
        motion::app_slot(row, slot, self.scroll, scale, transition, self.motion_sample)
    }

    /// An app's animated slot rectangle on screen, in physical pixels.
    fn item_rect(&self, slot: usize) -> RECT {
        let scale = self.layout_scale();
        let row = self.shown_row();
        let (left, _) = self.item_position(row, slot, scale);
        let [_, cross, _, _] = row.button_rect(slot, scale);
        self.span_rect(left, row.button_step(slot, scale), cross, row.button_cross(slot, scale))
    }

    /// A span of the dock's row on screen: where it starts and how far it runs
    /// along the row, and where it starts and how wide it is across it, in
    /// DIPs. Inside the launcher the row scales to the launcher's rect; across
    /// the row the dock keeps its thickness, pinned to the edge it grew from.
    fn span_rect(&self, along: f32, along_extent: f32, cross: f32, cross_extent: f32) -> RECT {
        let scale = self.scale();
        let px = |dip: f32| (dip * scale).round() as i32;
        let rect = self.surface_rect;
        let thickness = self.cross_px();
        if !self.edge.vertical() {
            let x = |dip| match rect {
                Some(rect) => {
                    rect.left
                        + (px(dip) as f32 * (rect.right - rect.left) as f32 / self.width.max(1) as f32).round() as i32
                }
                None => self.corner().0 + px(dip),
            };
            let top = rect.map_or(self.top + self.slide_offset(thickness), |r| r.bottom - thickness);
            return RECT {
                left: x(along),
                top,
                right: x(along + along_extent),
                bottom: top + thickness,
            };
        }
        let y = |dip| match rect {
            Some(rect) => {
                rect.top
                    + (px(dip) as f32 * (rect.bottom - rect.top) as f32 / self.along_px().max(1) as f32).round() as i32
            }
            None => self.corner().1 + px(dip),
        };
        let left = match (rect, self.edge) {
            (Some(r), logic::Edge::Left) => r.left,
            (Some(r), _) => r.right - thickness,
            (None, logic::Edge::Left) => self.left - self.slide_offset(thickness),
            (None, _) => self.left + self.slide_offset(thickness),
        };
        RECT {
            left: left + px(cross),
            top: y(along),
            right: left + px(cross + cross_extent),
            bottom: y(along + along_extent),
        }
    }

    /// Tells the tray host where icons are, for apps that place their
    /// windows by Shell_NotifyIconGetRect. Hidden icons point at the chevron.
    fn publish_rects(&self) {
        let Some(host) = &self.tray_host else { return };
        let mut rects = tray_host::Rects {
            fallback: self.part_rect(logic::Part::Chevron),
            ..Default::default()
        };
        for (position, &index) in self.inline.iter().enumerate() {
            if let Some(rect) = self.part_rect(logic::Part::Tray(position)) {
                rects.icons.insert(self.tray[index].icon.key(), rect);
            }
        }
        if self.flyout_open {
            let geometry = self.flyout_geometry();
            let window = self.flyout_window_rect();
            for (position, &index) in self.flyout_icons().iter().enumerate() {
                if let Some(rect) = self.cell_rect(&geometry, window, position) {
                    rects.icons.insert(self.tray[index].icon.key(), rect);
                }
            }
        }
        host.set_rects(rects);
    }

    /// Rereads the tray host's icons.
    /// Whether the dock has a notification area: it hosts one, or mocks one.
    fn has_tray(&self) -> bool {
        self.tray_host.is_some() || mock::on()
    }

    fn sync_tray(&mut self) {
        let icons = if mock::on() {
            mock::tray()
        } else {
            self.tray_host.as_ref().map(TrayHost::icons).unwrap_or_default()
        };
        let size = tray::icon_size(self.dpi);
        let old_tray = std::mem::take(&mut self.tray);
        let old_positions = tray_positions(&old_tray, &self.inline, self.flyout_icons(), self.flyout_layout());
        let (next_tray, mut next_inline, mut next_hidden) = tray::update(&old_tray, icons, size);
        if self.edge.vertical() && self.monitor_bounds != RECT::default() {
            let scale = self.layout_scale();
            let available =
                (self.monitor_bounds.bottom - self.monitor_bounds.top) as f32 * 96.0 / self.dpi as f32 - 8.0 * scale;
            let inline = self
                .fit_side(available, scale, &next_tray, next_inline.len(), self.scroll)
                .tray
                .map_or(0, |tray| tray.inline);
            if inline < next_inline.len() {
                next_inline.truncate(inline);
                next_hidden = tray::hidden_indices(next_tray.len(), &next_inline);
            }
        }
        let shown = &next_hidden[..next_hidden.len().min(self.flyout_limit)];
        let next_positions = tray_positions(&next_tray, &next_inline, shown, self.flyout_layout());
        self.update_tray_motion(&old_tray, old_positions, &next_positions);
        self.tray = next_tray;
        self.inline = next_inline;
        self.hidden = next_hidden;
        self.refresh_flyout_labels();
        if self.flyout_hover.is_some_and(|i| i >= self.hidden.len()) {
            self.flyout_hover = None;
        }
        let stale = match self.tip_target {
            Some(tray::Tip::Inline(i)) => i >= self.inline.len(),
            Some(tray::Tip::Flyout(i)) => i >= self.hidden.len(),
            Some(tray::Tip::Chevron) => self.tray_host.is_none() || self.hidden.is_empty(),
            Some(tray::Tip::Clock) => false,
            Some(tray::Tip::Status(_) | tray::Tip::Plugin(..)) => false,
            // The desktop pill has nothing to do with the tray.
            None => false,
        };
        if stale {
            self.hide_tip();
        }
        let flyout_empty = match self.flyout_presenter {
            TrayFlyoutPresenter::Grid => self.flyout_size() == (0.0, 0.0),
            TrayFlyoutPresenter::List { .. } => self.hidden.is_empty(),
        };
        if self.tray_host.is_none() || flyout_empty {
            self.close_flyout();
        }
        self.place();
        if self.held {
            self.apply_hold();
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Shows the demo's held flyout or tooltip once the icons are known.
    fn apply_hold(&mut self) {
        if self.tray_host.is_none()
            && !matches!(
                self.hover_part,
                Some(logic::Part::Status | logic::Part::Icon(_) | logic::Part::Clock | logic::Part::Plugin(..))
            )
        {
            return;
        }
        if let Some(hover) = self.held_flyout {
            if !self.flyout_open {
                self.open_flyout();
            }
            self.flyout_hover = hover.filter(|&i| i < self.flyout_icons().len());
            self.tip_target = self.flyout_hover.map(tray::Tip::Flyout);
        } else {
            self.tip_target = match self.hover_part {
                Some(part @ (logic::Part::Status | logic::Part::Icon(_))) => Some(tray::Tip::Status(part)),
                Some(logic::Part::Chevron) => Some(tray::Tip::Chevron),
                Some(logic::Part::Clock) => Some(tray::Tip::Clock),
                Some(logic::Part::Plugin(id, index)) => Some(tray::Tip::Plugin(id, index)),
                Some(logic::Part::Tray(i)) if i < self.inline.len() => Some(tray::Tip::Inline(i)),
                _ => None,
            };
        }
        self.show_tip();
        unsafe {
            let _ = InvalidateRect(Some(self.flyout), None, false);
        }
    }

    /// Width between the side dock and the far edge of the work area.
    fn side_popup_width(&self, work: RECT, gap: i32) -> i32 {
        match self.edge {
            logic::Edge::Bottom => work.right - work.left - 2 * gap,
            logic::Edge::Left => work.right - (self.left + self.cross_px()).max(work.left) - 2 * gap,
            logic::Edge::Right => self.left.min(work.right) - work.left - 2 * gap,
        }
    }

    /// Where a popup sits: above the dock across the bottom, beside it down a
    /// side. Along the row it centers on the anchor and stays on the monitor.
    fn popup_origin(&self, anchor: RECT, width: i32, height: i32, gap: i32, monitor: RECT) -> (i32, i32) {
        match self.edge {
            logic::Edge::Bottom => (
                ((anchor.left + anchor.right - width) / 2)
                    .min(monitor.right - gap - width)
                    .max(monitor.left + gap),
                self.top - gap - height,
            ),
            logic::Edge::Left => {
                let y = ((anchor.top + anchor.bottom - height) / 2)
                    .min(monitor.bottom - gap - height)
                    .max(monitor.top + gap);
                (
                    (self.left + self.cross_px() + gap)
                        .max(monitor.left + gap)
                        .min(monitor.right - gap - width),
                    y,
                )
            }
            logic::Edge::Right => {
                let y = ((anchor.top + anchor.bottom - height) / 2)
                    .min(monitor.bottom - gap - height)
                    .max(monitor.top + gap);
                (
                    (self.left - gap - width)
                        .min(monitor.right - gap - width)
                        .max(monitor.left + gap),
                    y,
                )
            }
        }
    }

    /// Sends a gesture on `tray[index]` to its app, as Explorer would.
    /// `center` is the icon's center on screen.
    fn click_tray(&mut self, index: usize, action: Action, center: POINT) {
        let Some(shown) = self.tray.get(index) else { return };
        let key = shown.icon.key();
        let double = Duration::from_millis(unsafe { GetDoubleClickTime() }.into());
        let action = match action {
            Action::Click
                if self
                    .tray_click
                    .is_some_and(|(last, at)| last == key && at.elapsed() < double) =>
            {
                self.tray_click = None;
                Action::DoubleClick
            }
            Action::Click => {
                self.tray_click = Some((key, Instant::now()));
                Action::Click
            }
            other => other,
        };
        self.hide_tip();
        if let Err(error) = tray_host::invoke(&self.tray[index].icon, action, center.x, center.y) {
            eprintln!("Dock notification icon: {error}");
            // No menu opens, so there is none to watch.
            if action == Action::Menu {
                self.end_flyout_menu();
            }
        }
    }

    /// An inline icon's gesture; its anchor is the icon's center.
    fn click_inline(&mut self, position: usize, action: Action) {
        let (Some(&index), Some(rect)) = (self.inline.get(position), self.part_rect(logic::Part::Tray(position)))
        else {
            return;
        };
        let center = POINT {
            x: (rect.left + rect.right) / 2,
            y: (rect.top + rect.bottom) / 2,
        };
        self.click_tray(index, action, center);
    }

    /// The item in a visible slot.
    fn item_at(&self, slot: usize) -> Option<&Item> {
        self.button_at(slot).map(|button| button.item)
    }

    fn part_tip(part: Option<logic::Part>) -> Option<tray::Tip> {
        match part {
            Some(part @ (logic::Part::Status | logic::Part::Icon(_))) => Some(tray::Tip::Status(part)),
            Some(logic::Part::Chevron) => Some(tray::Tip::Chevron),
            Some(logic::Part::Clock) => Some(tray::Tip::Clock),
            Some(logic::Part::Tray(i)) => Some(tray::Tip::Inline(i)),
            Some(logic::Part::Plugin(id, index)) => Some(tray::Tip::Plugin(id, index)),
            _ => None,
        }
    }

    fn sync_hover_popups(&mut self, now: Instant) {
        if self.card.is_some() {
            if self.hover_part.is_some() && self.hover_part == self.card_part() {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), CARD_HIDE_TIMER);
                }
            } else if self.aiming_at_card(now) {
                unsafe {
                    SetTimer(Some(self.hwnd), CARD_HIDE_TIMER, logic::AIM_HOLD_MS, None);
                }
                return;
            }
        }
        let slot = if self.hover_part.is_none() { self.hover } else { None };
        if slot != self.windows_slot && self.aiming_at_windows(now) {
            self.hover_tip(None);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), WINDOWS_HIDE_TIMER, logic::AIM_HOLD_MS, None);
            }
        } else {
            self.hover_tip(Self::part_tip(self.hover_part));
            self.hover_windows(slot);
        }
    }

    /// Client coordinates in the row's own axes: along the row first, then
    /// across it. Down a side those are the window's y and x respectively.
    fn row_point(&self, lp: LPARAM) -> (f32, f32) {
        let (x, y) = self.client_dips(lp);
        if self.edge.vertical() { (y, x) } else { (x, y) }
    }

    /// A mouse message's client point, in DIPs.
    fn client_dips(&self, lp: LPARAM) -> (f32, f32) {
        let scale = self.scale();
        let point = lparam_point(lp);
        (point.x as f32 / scale, point.y as f32 / scale)
    }

    /// The pointer's coordinate along the row, in physical pixels.
    fn along_coord(&self, lp: LPARAM) -> i32 {
        let point = lparam_point(lp);
        if self.edge.vertical() { point.y } else { point.x }
    }

    /// The pointer's screen coordinate along the row, in physical pixels.
    fn along_screen(&self, lp: LPARAM) -> i32 {
        let mut point = lparam_point(lp);
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut point);
        }
        if self.edge.vertical() { point.y } else { point.x }
    }

    fn hit(&self, lp: LPARAM) -> Option<usize> {
        let (along, cross) = self.row_point(lp);
        let row = self.shown_row();
        let scale = self.layout_scale();
        if self.app_motion.is_empty() {
            return row.hit(along, cross, scale);
        }
        (usize::from(!row.launcher)..=row.apps.count).rev().find(|&index| {
            let (left, opacity) = self.item_position(row, index, scale);
            let [_, near, _, far] = row.button_rect(index, scale);
            opacity > 0.0 && motion::contains([left, near, left + row.button_step(index, scale), far], along, cross)
        })
    }

    fn hit_part(&self, lp: LPARAM) -> Option<logic::Part> {
        let (along, cross) = self.row_point(lp);
        let row = self.shown_row();
        let scale = self.layout_scale();
        if self.tray_motion.is_empty() {
            return row.part_hit(along, cross, row.parts(), scale);
        }
        row.parts().rev().find(|&part| {
            self.part_position(row, part, scale)
                .is_some_and(|(left, opacity)| opacity > 0.0 && row.part_contains(part, scale, left, along, cross))
        })
    }

    /// Opens Now, the calendar, or the tray target.
    fn click_part(&mut self, part: logic::Part) {
        let target = match part {
            logic::Part::Chevron => {
                self.toggle_flyout();
                return;
            }
            logic::Part::Tray(position) => {
                self.click_inline(position, Action::Click);
                return;
            }
            logic::Part::Status | logic::Part::Icon(_) => {
                unsafe {
                    let _ = PostMessageW(Some(self.owner), WM_SHOW_NOW, WPARAM(0), LPARAM(0));
                }
                return;
            }
            logic::Part::Plugin(id, index) => {
                self.acknowledge_plugin(id);
                if let Some(view) = self.plugins.view(id)
                    && let Some(action) = view.body.action_at(usize::from(index))
                {
                    self.activate_plugin(id, view.revision, action);
                }
                return;
            }
            logic::Part::Clock if self.plugins.clock_activate(wisp_plugin_api::ClockInput::Click) => return,
            // The clock opens Notifications on every edge, just like the taskbar.
            logic::Part::Clock => "ms-actioncenter:",
        };
        if let Err(error) = crate::launch::open(target) {
            eprintln!("Dock status: {error}");
        }
    }

    fn activate_plugin(
        &self,
        id: crate::plugins::SectionKey,
        revision: crate::plugins::Revision,
        action: wisp_plugin_api::Action,
    ) {
        if let Some(host) = self.plugins.activate(id, revision, action) {
            self.host_action(id, host);
        }
    }

    /// Asks the launcher window for what a plugin action opens, or opens an
    /// app the plugin's manifest declares.
    fn host_action(&self, id: crate::plugins::SectionKey, host: crate::plugins::HostAction) {
        let (message, wparam) = match host {
            crate::plugins::HostAction::OpenNow => (WM_SHOW_NOW, 0),
            crate::plugins::HostAction::OpenLauncher => {
                crate::plugins::ask_for_launcher(id.plugin());
                (WM_SHOW_LAUNCHER, 1)
            }
            crate::plugins::HostAction::OpenApp(target) => {
                let _ = crate::launch::open(&target);
                return;
            }
        };
        unsafe {
            let _ = PostMessageW(Some(self.owner), message, WPARAM(wparam), LPARAM(0));
        }
    }

    fn acknowledge_plugin(&mut self, id: crate::plugins::SectionKey) {
        if self.plugins.acknowledge(id) {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn wheel_clock(&mut self, delta: i16) -> bool {
        let previous = self.clock_wheel.take();
        let Some(target) = self.plugins.clock_target() else {
            return false;
        };
        let rest = previous
            .filter(|(owner, _)| *owner == target)
            .map_or(0, |(_, rest)| rest);
        let travel = rest + i32::from(delta);
        let notch = WHEEL_DELTA as i32;
        if let Some(steps) = std::num::NonZeroI16::new((travel / notch) as i16) {
            self.plugins.clock_activate(wisp_plugin_api::ClockInput::Scroll(steps));
        }
        self.clock_wheel = Some((target, travel % notch));
        true
    }

    fn wheel_plugin(&mut self, target: Option<logic::Part>, delta: i16) -> bool {
        let previous = self.plugin_wheel.take();
        let Some(part @ logic::Part::Plugin(id, index)) = target else {
            return false;
        };
        let rest = previous.filter(|(last, _)| *last == part).map_or(0, |(_, rest)| rest);
        let travel = rest + i32::from(delta);
        let notch = WHEEL_DELTA as i32;
        let steps = std::num::NonZeroI16::new((travel / notch) as i16);
        let scrolling = self.plugins.scroll(id, index, steps);
        if scrolling || self.plugins.attention(id) {
            self.acknowledge_plugin(id);
        }
        if scrolling {
            self.plugin_wheel = Some((part, travel % notch));
        }
        scrolling
    }

    fn set_plugin_environment(&mut self, edge: logic::Edge, dpi: u32) {
        use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
        use wisp_plugin_api::{Edge, Environment, Text};

        let mut language = [0; wisp_plugin_api::MAX_LANGUAGE + 1];
        let len = unsafe { LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut language), 0) };
        let language = if len > 1 {
            String::from_utf16_lossy(&language[..len as usize - 1])
        } else {
            "und".to_owned()
        };
        let accent = self.palette.accent;
        self.plugins.environment(Environment {
            dark: self.dark,
            accent: [accent.r, accent.g, accent.b].map(|channel| (channel * 255.0).round() as u8),
            edge: match edge {
                logic::Edge::Bottom => Edge::Bottom,
                logic::Edge::Left => Edge::Left,
                logic::Edge::Right => Edge::Right,
            },
            dpi: std::num::NonZeroU16::new(dpi.clamp(1, u16::MAX.into()) as u16).unwrap(),
            language: Text::new(&language).unwrap_or_else(|_| Text::new("und").unwrap()),
            reduced_motion: !self.animations_enabled,
        });
    }

    fn plugin_monitor_dpi(&self, monitor: HMONITOR) -> u32 {
        if let Some(dpi) = self.held_dpi {
            return dpi;
        }
        let (mut x, mut y) = (self.dpi, self.dpi);
        unsafe {
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        }
        x
    }

    fn sync_plugin_environment(&mut self) {
        if self.plugins.has_workers() {
            let dpi = self.plugin_monitor_dpi(self.reveal_target_monitor(None));
            self.set_plugin_environment(self.edge, dpi);
        }
    }

    fn sync_plugins(&mut self) {
        let (changed, layout) = self.plugins.take_updates(self.hwnd);
        if self.plugins.has_launcher_results() {
            // The launcher owns the rows; this window only drains the mailbox.
            unsafe {
                let _ = PostMessageW(Some(self.owner), WM_PLUGIN_RESULTS, WPARAM(0), LPARAM(0));
            }
        }
        self.keep_gone_views();
        self.renderer.prune_plugin_assets(&self.plugins);
        // The tray icon lives on the launcher's window, which may differ from
        // this dock's own window.
        for notice in self.plugins.take_notices() {
            crate::tray::notify_plugin(
                self.owner,
                &notice.name,
                notice.title.as_str(),
                notice.body.as_str(),
                notice.action.map(|action| (notice.plugin, notice.generation, action)),
            );
        }
        if !changed && !layout {
            return;
        }
        if layout {
            append_plugin_sections(&mut self.order, self.plugins.sections());
            self.plugin_wheel = None;
            self.finish_press(false);
            self.hide_tip();
            self.hide_windows();
            self.hover = None;
            self.hover_part = None;
            self.animate_hover();
            if self.visible && self.revealed && !self.locked {
                self.place();
            } else {
                self.layout_stale = true;
                self.sync_minimize_target();
            }
        } else if matches!(self.tip_target, Some(tray::Tip::Plugin(..)))
            && unsafe { IsWindowVisible(self.tip) }.as_bool()
        {
            self.show_tip();
        }
        if self.held
            && let Some(part) = self.held_plugin
        {
            self.hover_part = Some(part);
            self.apply_hold();
        }
        if self.plugins.has_attention() && self.visible && !self.suspended && !self.revealed && !self.locked {
            let cursor = (self.autohide && self.fixed.is_none()).then(|| cursor_pos().unwrap_or_default());
            if !self.attention_blocked_by_fullscreen(cursor) {
                self.listen(false);
                // The poll shows it once a desktop switch has settled.
                if !self.switching_desktops() {
                    self.reveal_at = cursor;
                    self.reveal();
                }
                self.start_poll(POLL_MS);
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Wheel `delta` over the dock switches desktops a notch at a time,
    /// negative toward the right.
    fn wheel_desktops(&mut self, delta: i32) {
        if self.desktop_switched.is_some_and(|at| at.elapsed() < DESKTOP_PAUSE) {
            self.desktop_travel = 0;
            return;
        }
        let (step, travel) = logic::wheel_desktop(self.desktop_travel, delta);
        self.desktop_travel = travel;
        let Some(right) = step else { return };
        // Explorer updates its list after the switch, so a showing pill knows better.
        let mut desktops = self.desktop_pill.take().unwrap_or_else(desktops::read);
        let target = if right {
            desktops.current + 1
        } else {
            desktops.current.wrapping_sub(1)
        };
        // Like Windows, the ends don't wrap around. The pill still shows where you are.
        if target < desktops.names.len() {
            desktops::switch(right);
            desktops.current = target;
            self.desktop_switched = Some(Instant::now());
        }
        self.show_desktops(desktops);
    }

    /// Shows the desktops in a pill above the dock for a moment.
    fn show_desktops(&mut self, desktops: desktops::Desktops) {
        self.hide_windows();
        if self.card.is_some() {
            self.hide_tip();
        }
        self.tip_target = None;
        self.tip_pending = None;
        let name = &desktops.names[desktops.current];
        let Ok((width, height)) = self.tip_renderer.measure_desktops(desktops.names.len(), name) else {
            return;
        };
        let scale = self.scale();
        let (width, height) = ((width * scale).ceil() as i32, (height * scale).ceil() as i32);
        let gap = (6.0 * scale).round() as i32;
        self.desktop_pill = Some(desktops);
        let (x, y) = if self.edge.vertical() {
            let info = self.window_monitor_info().unwrap_or_default();
            self.popup_origin(self.resting_rect(), width, height, gap, info.rcWork)
        } else {
            let mut dock = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut dock);
            }
            ((dock.left + dock.right - width) / 2, dock.top - gap - height)
        };
        self.show_tip_at(x, y, width, height, false);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIP_TIMER);
            if !self.held {
                SetTimer(Some(self.hwnd), DESKTOP_TIMER, DESKTOP_PILL_MS, None);
            }
        }
    }

    /// Wheel `delta` over sound's placement changes volume by 2% a notch.
    fn wheel_volume(&mut self, delta: i32) {
        let Some(volume) = self.status.volume else {
            return;
        };
        let (percent, rest) = logic::wheel_volume(volume.percent, self.wheel + delta);
        self.wheel = rest;
        if percent != volume.percent
            && let Err(error) = crate::commands::audio::set_volume(percent)
        {
            eprintln!("Dock volume: {error}");
        }
        self.update_status();
    }

    fn status_items(&self, part: logic::Part) -> Vec<logic::StatusItem> {
        match part {
            logic::Part::Icon(item) => vec![item],
            logic::Part::Status => logic::STATUS_ITEMS
                .into_iter()
                .filter(|item| self.status_placement.group[*item as usize])
                .collect(),
            _ => Vec::new(),
        }
    }

    fn refresh_radios(&mut self, age: Duration) {
        let wifi = self.status_placement.visible(logic::StatusItem::Wifi);
        let bluetooth = self.status_placement.visible(logic::StatusItem::Bluetooth);
        if wifi || bluetooth {
            self.radio_worker.refresh(self.hwnd, WM_RADIOS, age, wifi, bluetooth);
        }
    }

    fn refresh_status_tip(&mut self) {
        if matches!(self.tip_target, Some(tray::Tip::Status(_))) && unsafe { IsWindowVisible(self.tip) }.as_bool() {
            self.show_tip();
        }
    }

    /// Rereads the status, redrawing if it changed.
    fn update_status(&mut self) {
        let _span = crate::util::perf::Span::new("status");
        if self.visible && self.revealed && !self.suspended && !self.fullscreen {
            self.refresh_radios(status::RADIO_POLL);
        }
        let status = status::read(self.status_placement);
        if status != self.status {
            self.status = status;
            self.refresh_status_tip();
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn activate_window(&self, hwnd: isize, is_uac: bool) -> std::result::Result<(), String> {
        let popup = (!self.attention.is_empty())
            .then(|| self.attention.source(hwnd))
            .flatten()
            .filter(|&src| open_windows::is_live_popup_window(src));
        let target = popup.unwrap_or(hwnd);
        if is_uac || popup.is_some_and(open_windows::is_uac_hwnd) {
            open_windows::focus_uac(target)
        } else {
            open_windows::focus(target)
        }
    }

    fn click(&mut self, index: usize, new_instance: bool) -> Option<Outside> {
        if index == 0 {
            unsafe {
                let _ = PostMessageW(Some(self.owner), WM_SHOW_LAUNCHER, WPARAM(0), LPARAM(0));
            }
            return None;
        }
        let button = self.button_at(index)?;
        self.click_button(button, new_instance, false)
    }

    fn click_app(&self, item: &Item, new_instance: bool, cycle: bool) -> Option<Outside> {
        self.click_button(presenter::ButtonView { item, window: None }, new_instance, cycle)
    }

    fn click_button(&self, button: presenter::ButtonView<'_>, new_instance: bool, cycle: bool) -> Option<Outside> {
        let item = button.item;
        let windows = button.windows();
        let z_order = button
            .window
            .map_or(item.z_order.as_slice(), |window| std::slice::from_ref(&window.hwnd));
        if new_instance || windows.is_empty() {
            return (!item.is_uac).then(|| Outside::Launch(self.launch(&item.app, false)));
        }
        let foreground = unsafe { GetForegroundWindow() }.0 as isize;
        let attention_target = (!self.attention.is_empty())
            .then(|| {
                logic::first_attention_window(
                    z_order,
                    |hwnd| open_windows::is_attention_satisfied(foreground, hwnd),
                    |hwnd| self.attention.contains(hwnd),
                )
            })
            .flatten();
        let target = if let Some(target) = attention_target {
            Some(target)
        } else if let Some(focused) = windows.iter().find(|w| open_windows::is_foreground(w.hwnd)) {
            // Use the least recently focused window so repeated shortcuts visit
            // every window even as Windows changes their z-order.
            let next = cycle
                .then(|| logic::next_window(z_order, focused.hwnd, window_focus_seq))
                .flatten();
            if next.is_none() {
                record_window_focus(focused.hwnd);
                if let Err(error) = open_windows::minimize(focused.hwnd) {
                    eprintln!("Dock minimize: {error}");
                }
            }
            next
        } else {
            logic::preferred_window(z_order, window_focus_seq)
        };
        if let Some(target) = target {
            record_window_focus(target);
            if let Err(error) = self.activate_window(target, item.is_uac) {
                eprintln!("Dock activation: {error}");
            }
        }
        None
    }

    /// Starts `app`, or another instance of it, as clicking it in Start would.
    fn launch(&self, app: &AppEntry, admin: bool) -> Launch {
        Launch {
            app: app.clone(),
            known: self.apps.iter().any(|known| known.id == app.id),
            admin,
            owner: self.owner,
        }
    }

    /// The app at a dock slot: its ID, its file and its windows.
    fn app_at(&self, index: usize) -> Option<(String, Option<String>, Vec<isize>)> {
        let item = self.item_at(index)?;
        let id = item.app.id.clone();
        // A pin made before the index knew the app may lack the file the index has.
        let path = item
            .app
            .shortcut_file()
            .map(str::to_owned)
            .or_else(|| item.app.path.clone())
            .or_else(|| {
                self.apps
                    .iter()
                    .find(|known| known.id.eq_ignore_ascii_case(&id))
                    .and_then(|known| known.path.clone())
            });
        Some((id, path, item.windows.iter().map(|window| window.hwnd).collect()))
    }

    /// Starts reading the hovered app's Jump List, so its menu opens ready.
    fn prefetch_jump_list(&self) {
        if let Some((id, path, windows)) = self.hover.and_then(|index| self.app_at(index)) {
            jump_lists::prefetch(&id, path.as_deref(), &windows);
        }
    }

    fn dragging(&self) -> bool {
        self.press.as_ref().is_some_and(|press| press.dragging)
    }

    /// Captures an app or section press until it becomes a click or a drag.
    fn press(&mut self, lp: LPARAM) {
        self.finish_press(false);
        self.suppress_click = false;
        self.swipe_settle = None;
        self.lift = None;
        if self.locked {
            return;
        }
        let scale = self.layout_scale();
        let x = self.along_coord(lp) as f32 * 96.0 / self.dpi as f32;
        let part = self.hit_part(lp);
        let target = if let Some(item) = self.hit(lp).and_then(|slot| self.item_at(slot)) {
            if item.is_uac {
                return;
            }
            PressTarget::App(item.app.id.clone())
        } else {
            // Notification icons keep their app-owned click behavior.
            if matches!(part, Some(logic::Part::Tray(_))) {
                return;
            }
            PressTarget::Section(self.row_layout().section_at(x, scale))
        };
        // A card that offers a swipe follows the pointer instead of
        // reordering, unless the press is held first. See `drag_to`.
        let swipe = part.and_then(|part| match part {
            logic::Part::Plugin(id, 0) => {
                let view = self.plugins.view(id)?;
                let card = view.body.card.as_ref()?;
                let actions = card.swipe?;
                (actions.previous.is_some() || actions.next.is_some()).then_some(SwipePress {
                    id,
                    revision: view.revision,
                    actions,
                    offset: 0.0,
                    active: false,
                })
            }
            _ => None,
        });
        // Every reorderable item can lift: an app by its ID, a dock part by
        // itself, or a part-less section by its key.
        let lift = match &target {
            PressTarget::App(id) => Some(LiftId::App(id.clone())),
            PressTarget::Section(section) => Some(match part {
                Some(part) => LiftId::Part(part),
                None => LiftId::Section(*section),
            }),
        };
        let holds = lift.is_some();
        self.press = Some(Press {
            target,
            sections: self.order.clone(),
            origin: self.along_screen(lp),
            started: Instant::now(),
            dragging: false,
            swipe,
            lift,
            group: false,
            order: self.items.iter().map(|item| item.key.clone()).collect(),
            pins: self.pinned.clone(),
        });
        unsafe {
            SetCapture(self.hwnd);
            if holds {
                SetTimer(
                    Some(self.hwnd),
                    LIFT_TIMER,
                    motion::REORDER_HOLD.as_millis() as u32,
                    None,
                );
            }
        }
    }

    /// Starts carrying the apps section: the app order returns to where the
    /// press found it, and the lift moves to the section.
    fn group_apps(&mut self) {
        let Some(press) = self.press.as_ref().filter(|press| !press.group) else {
            return;
        };
        let pins = press.pins.clone();
        let order = press.order.clone();
        self.press.as_mut().unwrap().group = true;
        self.pinned = pins;
        self.items
            .sort_by_key(|item| order.iter().position(|key| *key == item.key));
        self.project_buttons();
        // Every app lifts while the group is carried, held or not.
        match &mut self.lift {
            Some(lift) => lift.id = LiftId::Section(logic::Section::Apps),
            None => self.begin_lift(),
        }
        self.place();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Moves the apps section toward `x`, as a section drag does.
    fn move_apps_section(&mut self, x: f32, scale: f32) {
        let section = logic::Section::Apps;
        let target = self.row_layout().section_target(section, x, scale);
        if target != section {
            logic::move_section(&mut self.order, section, target);
            self.place();
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    /// Follows the pointer after the system's drag distance along the row.
    fn drag_to(&mut self, lp: LPARAM, released: bool) -> bool {
        if self.press.is_none() {
            return false;
        }
        if !released && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
            return self.finish_press(true);
        }
        let x = self.along_coord(lp);
        let along = self.along_screen(lp);
        let dpi = self.dpi;
        // A swipe that the hold overtakes is dropped, and the press reorders.
        let mut cancelling = None;
        let press = self.press.as_mut().unwrap();
        if !press.dragging {
            // A locked dock is on its way out: a drag must not bring it back.
            if self.locked {
                return self.finish_press(false);
            }
            let metric = if self.edge.vertical() { SM_CYDRAG } else { SM_CXDRAG };
            let threshold = unsafe { GetSystemMetricsForDpi(metric, dpi) }.max(1);
            let travel = along - press.origin;
            // On a swipeable card a quick drag is a swipe. Holding still first
            // lifts the card and keeps the dock's press-and-drag reordering.
            let gesture = swipe::gesture(travel as f32, threshold as f32, press.started.elapsed());
            let swiping = press.swipe.is_some() && gesture == swipe::Gesture::Swipe;
            let lifting = press.lift.is_some()
                && motion::lifts_on_drag(press.swipe.is_some(), gesture == swipe::Gesture::Reorder);
            if travel.abs() < threshold {
                return false;
            }
            press.dragging = true;
            if let Some(drag) = &mut press.swipe
                && swiping
            {
                drag.active = true;
                drag.offset = travel as f32 * 96.0 / dpi as f32;
            }
            self.hide_tip();
            self.hide_windows();
            self.close_flyout();
            self.hover = None;
            self.hover_part = None;
            self.animate_hover();
            self.revealed = true;
            self.start_slide(0.0);
            if swiping {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), LIFT_TIMER);
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
                return true;
            }
            if lifting {
                self.begin_lift();
            }
        } else if let Some(drag) = &mut press.swipe
            && drag.active
        {
            let held = press.started.elapsed() >= motion::REORDER_HOLD;
            if !swipe::yields_to_hold(held, swipe::crossed(drag.offset, self.app_icon_size)) {
                drag.offset = (along - press.origin) as f32 * 96.0 / dpi as f32;
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
                return true;
            }
            // The hold wins: settle the cover and let the drag reorder.
            drag.active = false;
            cancelling = Some((drag.id, drag.offset));
        }
        if let Some((id, offset)) = cancelling {
            self.settle_swipe(id, offset, false);
            self.begin_lift();
        }
        let scale = self.layout_scale();
        let x = x as f32 * 96.0 / self.dpi as f32;
        let id = match &self.press.as_ref().unwrap().target {
            PressTarget::Section(section) => {
                let section = *section;
                let target = self.row_layout().section_target(section, x, scale);
                if target != section {
                    logic::move_section(&mut self.order, section, target);
                    self.place();
                    unsafe {
                        let _ = InvalidateRect(Some(self.hwnd), None, false);
                    }
                }
                return true;
            }
            PressTarget::App(id) => id.clone(),
        };
        let grouped = self.press.as_ref().unwrap().group;
        if self.row_layout().app_drag(x, scale, grouped) == logic::AppDrag::Group {
            self.group_apps();
            self.move_apps_section(x, scale);
            return true;
        }
        let Some(from) = self
            .items
            .iter()
            .position(|item| !item.is_uac && item.app.id.eq_ignore_ascii_case(&id))
        else {
            self.finish_press(false);
            return true;
        };
        let row = self.row_layout();
        let target = if self.presenter.is_some() {
            self.buttons
                .get(self.scroll..self.scroll + row.apps.count)
                .and_then(|visible| {
                    presenter::drop_target(
                        row,
                        x,
                        scale,
                        visible,
                        self.pinned.len(),
                        self.scroll == self.pinned_buttons(),
                    )
                })
        } else {
            row.drop_target(x, scale, self.scroll, self.pinned.len())
        };
        if let Some(target) = target {
            let old_pins = self.pinned.len();
            if target.index == from && target.pinned == (from < old_pins) {
                return true;
            }
            let pins = logic::move_app(&mut self.items, from, target, old_pins);
            if from < old_pins || pins != old_pins {
                self.pinned = self.items[..pins].iter().map(|item| item.app.clone()).collect();
            }
            self.project_buttons();
            if pins != old_pins {
                self.place();
            } else {
                self.publish_scrolled_minimize_target();
                self.publish_rects();
            }
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
        true
    }

    /// Drops or cancels a drag. A drag never also activates the app.
    fn finish_press(&mut self, drop: bool) -> bool {
        let Some(press) = self.press.take() else {
            return false;
        };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), LIFT_TIMER);
            if GetCapture() == self.hwnd {
                let _ = ReleaseCapture();
            }
        }
        let lifted = self.lift.is_some();
        self.lower_lift();
        self.suppress_click |= press.dragging || !drop || lifted;
        if !press.dragging {
            return false;
        }
        if let Some(drag) = press.swipe.filter(|drag| drag.active) {
            if drop {
                self.run_swipe(drag);
            } else {
                self.settle_swipe(drag.id, drag.offset, false);
            }
            self.hover_part = None;
            self.animate_hover();
            return true;
        }
        if matches!(press.target, PressTarget::Section(_)) {
            if !drop {
                self.order = press.sections;
            } else if self.order != press.sections {
                let names: Vec<_> = self.order.iter().map(|section| section.name()).collect();
                match crate::config::Config::save_order(&names) {
                    Ok(()) => unsafe {
                        let _ = PostMessageW(Some(self.owner), crate::messages::WM_APP_RELOAD, WPARAM(0), LPARAM(0));
                    },
                    Err(error) => {
                        eprintln!("Dock order: {error}");
                        self.order = press.sections;
                    }
                }
            }
            self.update_pins();
        } else if !drop {
            self.order = press.sections;
            self.pinned = press.pins;
            self.items
                .sort_by_key(|item| press.order.iter().position(|key| *key == item.key));
            self.update_pins();
        } else {
            if self.order != press.sections {
                let names: Vec<_> = self.order.iter().map(|section| section.name()).collect();
                match crate::config::Config::save_order(&names) {
                    Ok(()) => unsafe {
                        let _ = PostMessageW(Some(self.owner), crate::messages::WM_APP_RELOAD, WPARAM(0), LPARAM(0));
                    },
                    Err(error) => {
                        eprintln!("Dock order: {error}");
                        self.order = press.sections;
                    }
                }
            }
            if self
                .pinned
                .iter()
                .map(|app| &app.id)
                .ne(press.pins.iter().map(|app| &app.id))
            {
                self.save_pins();
            } else {
                self.update_pins();
            }
        }
        self.hover_part = None;
        self.animate_hover();
        self.refresh();
        true
    }

    /// Runs a released swipe's action and settles its cover.
    fn run_swipe(&mut self, drag: SwipePress) {
        let skip = swipe::skip(drag.offset, self.edge.vertical(), &drag.actions);
        let crossed = swipe::crossed(drag.offset, self.app_icon_size);
        if let Some(skip) = skip.filter(|_| crossed)
            && let Some(action) = swipe::action(skip, &drag.actions)
        {
            self.activate_plugin(drag.id, drag.revision, wisp_plugin_api::Action::Plugin(action));
        }
        self.settle_swipe(drag.id, drag.offset, skip.is_some() && crossed);
    }

    /// Fades the cover from `offset` back to rest. Reduced motion just drops it.
    fn settle_swipe(&mut self, id: crate::plugins::SectionKey, offset: f32, ran: bool) {
        if !self.animations_enabled || offset == 0.0 {
            self.swipe_settle = None;
            return;
        }
        use crate::motion::{BASE, Curve, QUICK, Tween};
        // A skipped track settles quickly out of the way; a cover that did not
        // cross returns at the standard pace. Neither overshoots.
        let (duration, curve) = if ran {
            (QUICK, Curve::Exit)
        } else {
            (BASE, Curve::Enter)
        };
        self.swipe_settle = Some(SwipeSettle {
            id,
            offset: Tween::new(Instant::now(), offset, 0.0, duration, curve),
        });
        self.request_frame();
    }

    fn step_swipe(&mut self, now: Instant) {
        if self.swipe_settle.as_ref().is_some_and(|settle| settle.offset.done(now)) {
            self.swipe_settle = None;
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Starts the lift that shows a held item can be reordered. Reduced motion
    /// shows it at once.
    fn begin_lift(&mut self) {
        if self.lift.is_some() {
            return;
        }
        let Some(id) = self.press.as_ref().and_then(|press| {
            if press.group {
                Some(LiftId::Section(logic::Section::Apps))
            } else {
                press.lift.clone()
            }
        }) else {
            return;
        };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), LIFT_TIMER);
        }
        let now = Instant::now();
        let level = if self.animations_enabled {
            crate::motion::Tween::new(now, 0.0, 1.0, crate::motion::QUICK, crate::motion::Curve::Enter)
        } else {
            crate::motion::Tween::settled(now, 1.0)
        };
        self.lift = Some(Lift { id, level });
        if self.animations_enabled {
            self.request_frame();
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Settles a lifted item back after release or cancel.
    fn lower_lift(&mut self) {
        let Some(lift) = &mut self.lift else {
            return;
        };
        if !self.animations_enabled {
            self.lift = None;
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            return;
        }
        lift.level
            .retarget(Instant::now(), 0.0, crate::motion::QUICK, crate::motion::Curve::Exit);
        self.request_frame();
    }

    fn step_lift(&mut self, now: Instant) {
        let Some(lift) = &mut self.lift else {
            return;
        };
        if lift.level.done(now) {
            if lift.level.target() == 0.0 {
                self.lift = None;
            } else {
                // Keep the lifted look without asking for more frames.
                lift.level.snap();
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn toggle_pin(&mut self, id: &str) {
        if let Some(at) = self.pinned.iter().position(|pin| pin.id.eq_ignore_ascii_case(id)) {
            self.pinned.remove(at);
        } else if let Some(item) = self
            .items
            .iter()
            .find(|item| !item.is_uac && item.app.id.eq_ignore_ascii_case(id))
        {
            self.pinned.push(bare_app(
                item.app.id.clone(),
                item.app.name.clone(),
                item.app.path.clone(),
            ));
        } else {
            return;
        }
        self.save_pins();
    }

    fn pin_files(&mut self, files: Vec<String>) {
        if !self.visible || !self.revealed || self.suspended || self.locked {
            return;
        }
        self.finish_press(false);
        let before = self.pinned.len();
        for file in files {
            let Some(mut pin) = pins::Pin::from_file(file) else {
                continue;
            };
            if crate::launch::shortcut_file(&pin.id, pin.path.as_deref()).is_none()
                && let Some(app) = logic::match_app(&self.apps, &pin.id, None)
            {
                pin.id.clone_from(&app.id);
                pin.name.clone_from(&app.name);
                pin.path.clone_from(&app.path);
            }
            if !self.pinned.iter().any(|app| pin.matches(&app.id, app.path.as_deref())) {
                self.pinned.push(bare_app(pin.id, pin.name, pin.path));
            }
        }
        if self.pinned.len() != before {
            logic::migrate_packaged_pins(&mut self.pinned, &self.apps);
            self.save_pins();
            self.refresh();
        }
    }

    fn save_pins(&mut self) {
        for app in &mut self.pinned {
            read_pin_shortcut(app);
        }
        let pins: Vec<_> = self
            .pinned
            .iter()
            .map(|app| pins::Pin {
                id: app.id.clone(),
                name: app.name.clone(),
                path: app.path.clone(),
            })
            .collect();
        if let Err(error) = pins::save(&crate::util::data_dir().join("dock-pins.toml"), &pins) {
            eprintln!("Dock pins: {error}");
            self.pinned = load_pins();
        }
        self.update_pins();
    }
}

fn load_pins() -> Vec<AppEntry> {
    if mock::on() {
        return mock::pins();
    }
    pins::load(&crate::util::data_dir().join("dock-pins.toml"))
        .into_iter()
        .map(|pin| {
            let mut app = bare_app(pin.id, pin.name, pin.path);
            read_pin_shortcut(&mut app);
            app
        })
        .collect()
}

fn read_pin_shortcut(app: &mut AppEntry) {
    if app.shortcut.is_none()
        && let Some(file) = app.shortcut_file()
    {
        app.shortcut = Some(crate::launch::shortcut_identity(file));
    }
}

/// Takes ownership of the shell's drop handle, including when the dock is hidden.
fn dropped_files(wp: WPARAM) -> Vec<String> {
    let drop = HDROP(wp.0 as _);
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        let files = (0..count)
            .filter_map(|i| {
                let len = DragQueryFileW(drop, i, None);
                let mut path = vec![0; len as usize + 1];
                (len != 0 && DragQueryFileW(drop, i, Some(&mut path)) == len)
                    .then(|| String::from_utf16_lossy(&path[..len as usize]))
            })
            .collect();
        DragFinish(drop);
        files
    }
}

/// An app the dock knows only by its ID, name and file: a pin, or a running
/// program the index doesn't list.
fn bare_app(id: String, name: String, path: Option<String>) -> AppEntry {
    AppEntry {
        shortcut: None,
        location: None,
        aliases: Vec::new(),
        id,
        name,
        path,
    }
}

fn app_slot<T>(items: &[T], number: usize) -> Option<&T> {
    items.get(number.checked_sub(1)?)
}

fn read_window_aumid(window: &Window) -> Option<String> {
    // A window that names no app may still belong to a packaged one whose process does.
    window_aumid(HWND(window.hwnd as _))
        .or_else(|| logic::package_family(&window.exe).and_then(|_| open_windows::window_process_aumid(window.hwnd)))
}

fn window_aumid(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        // PKEY_AppUserModel_ID, defined here to avoid an unrelated storage feature.
        let key = PROPERTYKEY {
            fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
            pid: 5,
        };
        let mut value = store.GetValue(&key).ok()?;
        let result = PropVariantToStringAlloc(&value);
        let _ = PropVariantClear(&mut value);
        let ptr = result.ok()?;
        let text = ptr.to_string().ok();
        CoTaskMemFree(Some(ptr.0.cast()));
        text.filter(|text| !text.is_empty())
    }
}

/// A monitor's bounds and work area.
pub(super) fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool().then_some(info)
}

/// The pointer's place on screen.
fn cursor_pos() -> Option<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.is_ok().then_some(point)
}

/// Whether the left or right mouse button is down right now.
fn mouse_button_down() -> bool {
    unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0 }
}

/// A mouse message's point, in physical pixels.
fn lparam_point(lp: LPARAM) -> POINT {
    POINT {
        x: i32::from(lp.0 as i16),
        y: i32::from((lp.0 >> 16) as i16),
    }
}

/// A point packed the way a mouse message carries it.
fn point_lparam(point: POINT) -> LPARAM {
    LPARAM(((point.y as u16 as isize) << 16) | point.x as u16 as isize)
}

/// Asks Windows to report when the pointer leaves `hwnd`.
fn track_leave(hwnd: HWND) {
    unsafe {
        let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        });
    }
}

/// Moves a hover level to `goal` on the standard clock, from where it shows.
/// The duration never depends on the distance left to cover.
fn retarget_hover(level: &mut crate::motion::Tween, now: Instant, goal: f32) {
    if level.target() == goal {
        return;
    }
    let curve = crate::motion::Curve::towards(level.value(now), goal);
    level.retarget(now, goal, crate::motion::QUICK, curve);
}

/// The screen under the pointer, if the pointer is within its width.
fn cursor_monitor(cursor: POINT) -> Option<RECT> {
    let monitor = monitor_info(unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) })?.rcMonitor;
    (monitor.left..monitor.right).contains(&cursor.x).then_some(monitor)
}

fn has_monitor_across_side_edge(edge: logic::Edge, monitor: RECT, top: i32, height: i32) -> bool {
    let strip = match edge {
        logic::Edge::Left => RECT {
            left: monitor.left.saturating_sub(1),
            top,
            right: monitor.left,
            bottom: top.saturating_add(height),
        },
        logic::Edge::Right => RECT {
            left: monitor.right,
            top,
            right: monitor.right.saturating_add(1),
            bottom: top.saturating_add(height),
        },
        logic::Edge::Bottom => return false,
    };
    unsafe { !MonitorFromRect(&strip, MONITOR_DEFAULTTONULL).0.is_null() }
}

unsafe extern "system" fn window_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    forward_flyout_menu_event(event, hwnd, object, child);
    if matches!(event, EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND) {
        if blur_stale_if_near(hwnd, event == EVENT_SYSTEM_MINIMIZESTART) {
            schedule_strip();
        }
        return;
    }
    // IsWindow cannot distinguish a new window that reused a destroyed HWND.
    RECENT_FOREGROUND.with(|recent| {
        recent
            .borrow_mut()
            .forget_destroyed(hwnd.0 as isize, event, object, child)
    });
    let sample = if event == EVENT_SYSTEM_FOREGROUND {
        crate::flicker_log::note(
            crate::flicker_log::Event::Foreground,
            [crate::flicker_log::handle(hwnd), 0, 0, 0, 0],
        );
        remember_foreground(hwnd);
        track_foreground();
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // An empty desktop leaves no window in front, which changes what
        // shows beside the dock all the same.
        if pid == std::process::id() {
            false
        } else {
            let near = blur_stale_if_near(hwnd, false);
            let was_near = GLASS_FOREGROUND_NEAR.replace(near);
            near || was_near
        }
    } else {
        if !matches!(
            event,
            EVENT_OBJECT_DESTROY
                | EVENT_OBJECT_SHOW
                | EVENT_OBJECT_HIDE
                | EVENT_OBJECT_NAMECHANGE
                | EVENT_OBJECT_CLOAKED
                | EVENT_OBJECT_UNCLOAKED
        ) || object != OBJID_WINDOW.0
            || child != 0
            || hwnd.is_invalid()
        {
            return;
        }
        if event != EVENT_OBJECT_DESTROY && unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            return;
        }
        if matches!(event, EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED) && open_windows::is_uac_hwnd(hwnd.0 as isize) {
            EVENT_TARGET.with(|target| unsafe {
                let target = target.get();
                if !target.is_invalid() {
                    let _ = PostMessageW(
                        Some(target),
                        WM_REFRESH,
                        WPARAM(REFRESH_ATTENTION),
                        LPARAM(hwnd.0 as isize),
                    );
                }
            });
        }
        event != EVENT_OBJECT_NAMECHANGE
            && blur_stale_if_near(
                hwnd,
                matches!(event, EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED),
            )
    };
    if sample {
        moves::follow();
        schedule_strip();
    }
    EVENT_TARGET.with(|target| unsafe {
        let hwnd = target.get();
        if !hwnd.is_invalid() {
            let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(REFRESH_WINDOWS), LPARAM(0));
        }
    });
}

/// The band whose light leaks onto a dock at `dock` on `edge`: a little way
/// past its inner side, within `screen`.
fn edge_band(dock: RECT, screen: RECT, edge: logic::Edge, dpi: u32) -> Option<crate::theme::EdgeBand> {
    let gap = (2 * dpi / 96) as i32;
    let reach = crate::theme::Leak::REACH * dpi as i32 / 96;
    let (rect, vertical, near_first) = match edge {
        logic::Edge::Bottom => (
            RECT {
                top: dock.top - gap - reach,
                bottom: dock.top - gap,
                ..dock
            },
            false,
            false,
        ),
        logic::Edge::Left => (
            RECT {
                left: dock.right + gap,
                right: dock.right + gap + reach,
                ..dock
            },
            true,
            true,
        ),
        logic::Edge::Right => (
            RECT {
                left: dock.left - gap - reach,
                right: dock.left - gap,
                ..dock
            },
            true,
            false,
        ),
    };
    let rect = RECT {
        left: rect.left.max(screen.left),
        top: rect.top.max(screen.top),
        right: rect.right.min(screen.right),
        bottom: rect.bottom.min(screen.bottom),
    };
    (rect.right > rect.left && rect.bottom > rect.top).then_some(crate::theme::EdgeBand {
        rect,
        vertical,
        near_first,
        reach,
    })
}

/// The thin ring just around `dock`, within `screen`, as up to four strips.
pub(super) fn strip_ring(dock: RECT, screen: RECT, dpi: u32) -> [Option<RECT>; 4] {
    let gap = (3 * dpi / 96) as i32;
    let thick = (6 * dpi / 96) as i32;
    [
        RECT {
            top: dock.top - gap - thick,
            bottom: dock.top - gap,
            ..dock
        },
        RECT {
            top: dock.bottom + gap,
            bottom: dock.bottom + gap + thick,
            ..dock
        },
        RECT {
            left: dock.left - gap - thick,
            right: dock.left - gap,
            ..dock
        },
        RECT {
            left: dock.right + gap,
            right: dock.right + gap + thick,
            ..dock
        },
    ]
    .map(|strip| {
        let rect = RECT {
            left: strip.left.max(screen.left),
            top: strip.top.max(screen.top),
            right: strip.right.min(screen.right),
            bottom: strip.bottom.min(screen.bottom),
        };
        (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
    })
}

#[derive(Clone, Copy)]
struct GlassRead {
    fill: bool,
    edge: bool,
}

impl GlassRead {
    fn plan(self, bounds: GlassBounds) -> ([Option<RECT>; 4], Option<crate::theme::EdgeBand>) {
        let ring = if self.fill {
            strip_ring(bounds.dock, bounds.screen, bounds.dpi)
        } else {
            [None; 4]
        };
        (ring, bounds.band.filter(|_| self.edge))
    }
}

#[derive(Clone, Copy, PartialEq)]
struct GlassBounds {
    dock: RECT,
    screen: RECT,
    band: Option<crate::theme::EdgeBand>,
    dpi: u32,
}

impl GlassBounds {
    fn touches_strip(self, window: RECT) -> bool {
        let reach = (9 * self.dpi / 96) as i32;
        window.left < self.dock.right + reach
            && window.right > self.dock.left - reach
            && window.top < self.dock.bottom + reach
            && window.bottom > self.dock.top - reach
    }

    fn near(self, window: RECT) -> bool {
        near_dock(window, self.dock)
            || self.band.is_some_and(|band| {
                let rect = band.rect;
                window.left < rect.right
                    && window.right > rect.left
                    && window.top < rect.bottom
                    && window.bottom > rect.top
            })
    }
}

thread_local! {
    /// Where a visible, resting dock can read the glass around it.
    static GLASS_BOUNDS: Cell<Option<GlassBounds>> = const { Cell::new(None) };
    static GLASS_FOREGROUND_NEAR: Cell<bool> = const { Cell::new(false) };
    /// Windows near the dock, so a move away from it counts too.
    static NEAR_DOCK: RefCell<Vec<(isize, RECT)>> = const { RefCell::new(Vec::new()) };
}

/// Whether `window` comes close enough to `dock` to show in its blur.
fn near_dock(window: RECT, dock: RECT) -> bool {
    window.left < dock.right + BLUR_REACH
        && window.right > dock.left - BLUR_REACH
        && window.top < dock.bottom + BLUR_REACH
        && window.bottom > dock.top - BLUR_REACH
}

/// Notes the other apps' windows near `dock`, whose moves `nearby_moved`
/// follows even when the first one takes them away.
fn note_near_dock(bounds: GlassBounds) {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> windows::core::BOOL {
        let (bounds, near) = unsafe { &mut *(lp.0 as *mut (GlassBounds, &mut Vec<(isize, RECT)>)) };
        let mut rect = RECT::default();
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != std::process::id()
                && IsWindowVisible(hwnd).as_bool()
                && GetWindowRect(hwnd, &mut rect).is_ok()
                && bounds.near(rect)
            {
                near.push((hwnd.0 as isize, rect));
            }
        }
        windows::core::BOOL(1)
    }
    NEAR_DOCK.with(|near| {
        let mut near = near.borrow_mut();
        near.clear();
        let mut found = (bounds, &mut *near);
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
        }
    });
    moves::follow();
}

/// How far around the dock a moving window can reach into its blur, in
/// physical pixels.
const BLUR_REACH: i32 = 48;

/// A window moved. Only one near the dock, or one that just was, matters: it
/// can leave a smear in the blur.
fn nearby_moved(hwnd: HWND) {
    let Some(bounds) = GLASS_BOUNDS.get() else { return };
    let mut window = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut window) }.is_err() {
        return;
    }
    let id = hwnd.0 as isize;
    let near = bounds.near(window);
    // Known entries are top-level windows. Check ancestry only when a
    // window first enters the band, and search the cache once per event.
    let previous = NEAR_DOCK.with(|known| {
        let mut known = known.borrow_mut();
        if let Some(index) = known.iter().position(|(known, _)| *known == id) {
            if near {
                Some(std::mem::replace(&mut known[index].1, window))
            } else {
                Some(known.swap_remove(index).1)
            }
        } else {
            if near && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd {
                known.push((id, window));
            } else {
                return Some(window);
            }
            None
        }
    });
    if previous != Some(window) && (near || previous.is_some()) {
        if near_dock(window, bounds.dock) || previous.is_some_and(|old| near_dock(old, bounds.dock)) {
            BLUR_STALE.set(true);
        }
        schedule_glass(bounds.touches_strip(window) || previous.is_some_and(|old| bounds.touches_strip(old)));
    }
}

/// Marks the blur when a window shows or disappears near the dock, and
/// returns whether either the blur or the light past it needs a reading.
fn blur_stale_if_near(hwnd: HWND, gone: bool) -> bool {
    let Some(bounds) = GLASS_BOUNDS.get() else { return false };
    let mut window = RECT::default();
    let known_rect = unsafe { GetWindowRect(hwnd, &mut window).is_ok() };
    let near = known_rect && bounds.near(window);
    let previous = NEAR_DOCK.with(|known| {
        let mut known = known.borrow_mut();
        let id = hwnd.0 as isize;
        let index = known.iter().position(|(old, _)| *old == id);
        if gone {
            return index.map(|index| known.swap_remove(index).1);
        }
        if let Some(index) = index {
            let old = known[index].1;
            if near {
                known[index].1 = window;
            } else if known_rect {
                known.swap_remove(index);
            }
            return Some(old);
        }
        if near {
            known.push((id, window));
        }
        None
    });
    if (known_rect && near_dock(window, bounds.dock)) || previous.is_some_and(|old| near_dock(old, bounds.dock)) {
        BLUR_STALE.set(true);
    }
    near || previous.is_some()
}

thread_local! {
    /// When the wait for the screen to settle began.
    static STRIP_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
    static STRIP_LAST: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Whether any pending change reached the fill sampling strips.
    static STRIP_FULL: Cell<bool> = const { Cell::new(false) };
    /// Whether the pending reading is the second after a change.
    static STRIP_AGAIN: Cell<bool> = const { Cell::new(false) };
    static STRIP_EDGE_AGAIN: Cell<bool> = const { Cell::new(false) };
    /// Whether a window moved, appeared or went near the dock since its
    /// blur was last redone.
    static BLUR_STALE: Cell<bool> = const { Cell::new(false) };
}

/// Reads beside the dock once the screen settles: each change restarts the
/// wait, up to `STRIP_MOST`. The reading itself skips a hidden dock.
fn schedule_strip() {
    schedule_glass(true);
}

fn schedule_glass(full: bool) {
    let target = EVENT_TARGET.get();
    if target.is_invalid() || GLASS_BOUNDS.get().is_none() {
        return;
    }
    let now = Instant::now();
    let since = STRIP_SINCE.get().unwrap_or(now);
    if now.duration_since(since) < STRIP_MOST && unsafe { SetTimer(Some(target), STRIP_TIMER, STRIP_MS, None) } != 0 {
        STRIP_SINCE.set(Some(since));
        STRIP_AGAIN.set(false);
    }
    STRIP_LAST.set(Some(now));
    STRIP_FULL.set(STRIP_FULL.get() || full);
}

/// Records the window that generated the event, even if focus moved again.
fn remember_foreground(hwnd: HWND) {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return;
        }
        record_window_focus(open_windows::root_owner(hwnd.0 as isize));
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let _trace_timer = (msg == WM_TIMER).then(|| crate::util::perf::Span::new("dock_wm_timer"));
    unsafe {
        if msg == WM_WINDOWPOSCHANGED {
            crate::flicker_log::moved(None, lp);
        }
        let Some(filtered) = crate::theme::filter_broadcast(msg, wp, lp) else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        if filtered != msg {
            return wndproc(hwnd, filtered, wp, LPARAM(0));
        }
        if msg == WM_NCACTIVATE {
            return DefWindowProcW(hwnd, msg, WPARAM(1), LPARAM(-1));
        }
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        if msg == WM_NCCALCSIZE && wp.0 != 0 {
            return LRESULT(0);
        }
        if msg == WM_NCHITTEST {
            return LRESULT(HTCLIENT as isize);
        }
        if msg == WM_ERASEBKGND {
            return LRESULT(1);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const StateCell;
        if msg == WM_DROPFILES {
            let files = dropped_files(wp);
            if let Some(cell) = pointer.as_ref() {
                cell.run(None, move |s| s.pin_files(files));
                cell.drain();
            }
            return LRESULT(0);
        }
        if let Some(cell) = pointer.as_ref() {
            if cell.try_borrow_mut().is_err() {
                cell.defer_message(hwnd, msg, wp, lp);
                // DefWindowProc would destroy the window instead of our usual hide.
                if msg == WM_CLOSE {
                    return LRESULT(0);
                }
                // Validate paint / free raw input through DefWindowProc; discard stale input.
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            if msg == WM_DOCK_DRAIN {
                cell.drain();
                return LRESULT(0);
            }
        }
        let result = wndproc_inner(hwnd, msg, wp, lp);
        if let Some(cell) = pointer.as_ref() {
            cell.drain();
        }
        result
    }
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const StateCell;
        if !pointer.is_null()
            && let Ok(mut s) = (*pointer).try_borrow_mut()
        {
            if is_shell_hook_message(msg) {
                s.on_shell_hook(wp, lp);
                return LRESULT(0);
            }
            match msg {
                WM_SETTINGCHANGE | WM_POWERBROADCAST | WM_THEMECHANGED => {
                    let dark = s.dark;
                    let (backdrop, tint) = (s.backdrop, s.tint);
                    s.apply_material(dark, backdrop, tint);
                    // Battery level and charging arrive here too.
                    if msg == WM_POWERBROADCAST {
                        s.update_status();
                    }
                    if msg == WM_SETTINGCHANGE {
                        s.sync_animations();
                    }
                    s.sync_plugin_environment();
                }
                WM_DOCK_DODGE => {
                    if s.dodge_windows {
                        SetTimer(Some(hwnd), DODGE_TIMER, 100, None);
                    }
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == DODGE_TIMER => {
                    let _ = KillTimer(Some(hwnd), DODGE_TIMER);
                    dodge::ready();
                    // A hidden dock may hold another desktop's apps and length.
                    if s.update_dodge() {
                        s.refresh();
                    }
                    return LRESULT(0);
                }
                WM_DOCK_STATUS => {
                    s.update_status();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == CLOCK_TIMER => {
                    s.update_status();
                    arm_clock(hwnd);
                    return LRESULT(0);
                }
                WM_DOCK_BEHIND => {
                    s.take_behind();
                    return LRESULT(0);
                }
                WM_ARTWORK => {
                    s.artwork.drain();
                    s.place();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    return LRESULT(0);
                }
                WM_REFRESH => {
                    if wp.0 == REFRESH_ATTENTION {
                        s.on_uac_shown(lp.0);
                        return LRESULT(0);
                    }
                    // Anything but another app's windows changing lays the dock out again.
                    if wp.0 != REFRESH_WINDOWS {
                        s.relayout = true;
                    }
                    if !s.scheduled {
                        s.scheduled = SetTimer(Some(hwnd), REFRESH_TIMER, 100, None) != 0;
                    }
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == POLL_TIMER => {
                    s.poll((*pointer).modal.get() > 0);
                    return LRESULT(0);
                }
                WM_DOCK_DESKTOP => {
                    s.desktop_glass_changed();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == DESKTOP_GLASS_TIMER => {
                    s.read_desktop_glass();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == STRIP_TIMER => {
                    s.strip_elapsed();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == LEAK_TIMER => {
                    s.poll_leak();
                    return LRESULT(0);
                }
                WM_DOCK_WAKE => {
                    s.wake();
                    return LRESULT(0);
                }
                WM_INPUT => {
                    s.wake();
                    // Windows frees the input data in DefWindowProc.
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                WM_TIMER if wp.0 == TIP_TIMER => {
                    s.tip_timer();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == CARD_HIDE_TIMER => {
                    let _ = KillTimer(Some(hwnd), CARD_HIDE_TIMER);
                    if s.card.is_some() && !s.held {
                        let now = Instant::now();
                        if let Some(cursor) = cursor_pos() {
                            if s.over_card(cursor) {
                                return LRESULT(0);
                            }
                            let scale = s.scale();
                            s.card_aim.record(cursor, now, scale);
                        }
                        s.sync_hover_popups(now);
                    }
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == CARD_ANIM_TIMER => {
                    s.step_card_anim();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == LIFT_TIMER => {
                    // The timer can fire a tick early: wait out the rest
                    // instead of dropping the hold.
                    let (wait, lift) = match s.press.as_ref() {
                        Some(press) if !press.dragging && press.lift.is_some() => {
                            match motion::hold_left(press.started.elapsed()) {
                                Some(left) => (Some(left), false),
                                None => (None, true),
                            }
                        }
                        _ => (None, false),
                    };
                    match wait {
                        Some(left) => {
                            SetTimer(Some(hwnd), LIFT_TIMER, left.as_millis().max(1) as u32, None);
                        }
                        None => {
                            let _ = KillTimer(Some(hwnd), LIFT_TIMER);
                            if lift {
                                s.begin_lift();
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == DESKTOP_TIMER => {
                    let _ = KillTimer(Some(hwnd), DESKTOP_TIMER);
                    if s.desktop_pill.take().is_some() {
                        let now = Instant::now();
                        s.tip_reveal.hide(now);
                        if !s.animations_enabled {
                            s.tip_reveal.snap();
                        }
                        if s.tip_reveal.active() {
                            s.request_frame();
                        } else {
                            let _ = ShowWindow(s.tip, SW_HIDE);
                            let tip = s.tip;
                            s.tip_reveal.reset(tip);
                        }
                    }
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == WINDOWS_TIMER => {
                    s.windows_timer();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == WINDOWS_HIDE_TIMER => {
                    let _ = KillTimer(Some(hwnd), WINDOWS_HIDE_TIMER);
                    let Some(cursor) = cursor_pos() else {
                        s.hide_thumb_anim();
                        return LRESULT(0);
                    };
                    let now = Instant::now();
                    s.record_windows_aim(cursor, now);
                    let over = |window: HWND| {
                        let mut rect = RECT::default();
                        IsWindowVisible(window).as_bool()
                            && GetWindowRect(window, &mut rect).is_ok()
                            && (rect.left..rect.right).contains(&cursor.x)
                            && (rect.top..rect.bottom).contains(&cursor.y)
                    };
                    if over(s.windows) {
                        return LRESULT(0);
                    }
                    if over(s.hwnd) && (s.hover.is_some() || s.hover_part.is_some()) && !s.dragging() {
                        s.sync_hover_popups(now);
                        return LRESULT(0);
                    }
                    if s.aiming_at_windows(now) {
                        let _ = SetTimer(Some(hwnd), WINDOWS_HIDE_TIMER, logic::AIM_GLIDE_MS, None);
                    } else {
                        s.hide_thumb_anim();
                    }
                    return LRESULT(0);
                }
                WM_RADIOS => {
                    if let Some(radios) = s.radio_worker.take()
                        && s.visible
                        && s.revealed
                        && !s.suspended
                        && !s.fullscreen
                        && radios != s.radios
                    {
                        s.radios = radios;
                        s.refresh_status_tip();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }
                WM_DOCK_NUMBER => {
                    if s.win_number_keys
                        && let Some(item) = app_slot(&s.items, wp.0)
                        && let Some(outside) = s.click_app(item, lp.0 != 0, true)
                    {
                        drop(s);
                        (*pointer).run_outside(hwnd, outside);
                    }
                    return LRESULT(0);
                }
                WM_PLUGINS_CHANGED => {
                    s.sync_plugins();
                    return LRESULT(0);
                }
                WM_TRAY_CHANGED => {
                    s.sync_tray();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == REFRESH_TIMER => {
                    let _ = KillTimer(Some(hwnd), REFRESH_TIMER);
                    s.scheduled = false;
                    let relayout = std::mem::take(&mut s.relayout);
                    s.layout_unchanged_ok = !relayout;
                    s.refresh();
                    s.layout_unchanged_ok = false;
                    return LRESULT(0);
                }
                WM_DPICHANGED | WM_DISPLAYCHANGE => {
                    if msg == WM_DPICHANGED && s.plugins.has_workers() {
                        let edge = s.edge;
                        s.set_plugin_environment(edge, (wp.0 & 0xffff) as u32);
                    }
                    if msg == WM_DISPLAYCHANGE {
                        crate::minimize::clear();
                        s.edge_previous = None;
                        s.edge_held = None;
                        s.monitor_bounds = RECT::default();
                        // The chosen screen may have come back, or gone.
                        s.resolve_screen();
                        s.sync_plugin_environment();
                    }
                    s.sync_minimize_target();
                    s.finish_press(false);
                    s.hide_windows();
                    let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));
                    return LRESULT(0);
                }
                WM_CAPTURECHANGED => {
                    // A message held while the state was busy can arrive after
                    // a newer press took the capture again: only end a press
                    // that really lost it.
                    if GetCapture() != hwnd && s.press.is_some() {
                        s.finish_press(false);
                        s.finish_attention_scroll();
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    s.press(lp);
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    if s.drag_to(lp, false) {
                        return LRESULT(0);
                    }
                    let now = Instant::now();
                    if s.card.is_some() {
                        let mut screen = lparam_point(lp);
                        let _ = ClientToScreen(hwnd, &mut screen);
                        let scale = s.scale();
                        s.card_aim.record(screen, now, scale);
                    } else if s.windows_slot.is_some() && IsWindowVisible(s.windows).as_bool() {
                        let mut screen = lparam_point(lp);
                        let _ = ClientToScreen(hwnd, &mut screen);
                        s.record_windows_aim(screen, now);
                    }
                    let hover = s.hit(lp);
                    let hover_part = s.hit_part(lp).or_else(|| {
                        let (along, cross) = s.row_point(lp);
                        s.shown_row().icon_gap_hover(along, cross, s.layout_scale())
                    });
                    if s.hover != hover || s.hover_part != hover_part {
                        s.hover = hover;
                        s.hover_part = hover_part;
                        s.animate_hover();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    s.sync_hover_popups(now);
                    track_leave(hwnd);
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    if s.windows_slot.is_some()
                        && IsWindowVisible(s.windows).as_bool()
                        && let Some(cursor) = cursor_pos()
                    {
                        s.record_windows_aim(cursor, Instant::now());
                    }
                    s.hover = None;
                    s.hover_part = None;
                    s.animate_hover();
                    if s.card.is_some() {
                        SetTimer(Some(hwnd), CARD_HIDE_TIMER, WINDOWS_HIDE_MS, None);
                    } else {
                        s.hover_tip(None);
                    }
                    s.leave_windows();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    return LRESULT(0);
                }
                WM_LBUTTONUP | WM_MBUTTONUP => {
                    if msg == WM_LBUTTONUP {
                        if s.dragging() {
                            s.drag_to(lp, true);
                        }
                        s.finish_press(true);
                        if std::mem::take(&mut s.suppress_click) {
                            s.finish_attention_scroll();
                            return LRESULT(0);
                        }
                    }
                    // The dock never takes the focus, so the flyout can't see this click.
                    if s.hit_part(lp) != Some(logic::Part::Chevron) {
                        s.close_flyout();
                    }
                    s.hide_windows();
                    let mut outside = None;
                    if let Some(index) = s.hit(lp) {
                        outside = s.click(index, msg == WM_MBUTTONUP);
                    } else if let Some(part) = s.hit_part(lp)
                        && msg == WM_LBUTTONUP
                    {
                        s.click_part(part);
                    }
                    s.finish_attention_scroll();
                    let target = s.hwnd;
                    drop(s);
                    if let Some(outside) = outside {
                        (*pointer).run_outside(target, outside);
                    }
                    return LRESULT(0);
                }
                WM_RBUTTONUP => {
                    s.finish_press(false);
                    s.close_flyout();
                    s.hide_windows();
                    let outside = match context_hit(s.hit(lp), s.hit_part(lp)) {
                        ContextHit::QuickLink => s.quick_link_menu(lparam_point(lp)),
                        ContextHit::App(index) => s.menu_plan(index).map(|menu| Outside::AppMenu(Box::new(menu))),
                        ContextHit::Part(logic::Part::Chevron) => Some(s.chevron_menu()),
                        ContextHit::Part(part @ (logic::Part::Status | logic::Part::Icon(_))) => {
                            if let Err(error) = crate::launch::open(s.status_items(part)[0].settings()) {
                                eprintln!("Dock sound settings: {error}");
                            }
                            None
                        }
                        ContextHit::Part(logic::Part::Tray(position)) => {
                            s.click_inline(position, Action::Menu);
                            None
                        }
                        ContextHit::Part(logic::Part::Clock) => None,
                        ContextHit::Part(logic::Part::Plugin(id, _)) => {
                            s.acknowledge_plugin(id);
                            s.plugins.view(id).map(|view| {
                                Outside::PluginMenu(id, view.revision, menu::PluginMenu::new(&s, id, &view.body.menu))
                            })
                        }
                    };
                    s.finish_attention_scroll();
                    let target = s.hwnd;
                    drop(s);
                    if let Some(outside) = outside {
                        (*pointer).run_outside(target, outside);
                    }
                    return LRESULT(0);
                }
                WM_MOUSEWHEEL => {
                    s.hide_windows();
                    let delta = (wp.0 >> 16) as i16;
                    // Wheel messages carry screen coordinates.
                    let mut point = lparam_point(lp);
                    let _ = ScreenToClient(hwnd, &mut point);
                    let client = point_lparam(point);
                    let part = s.hit_part(client);
                    if part == Some(logic::Part::Clock) && s.wheel_clock(delta) {
                        return LRESULT(0);
                    }
                    if s.wheel_plugin(part, delta) {
                        return LRESULT(0);
                    }
                    if logic::wheel_changes_volume(part, s.status_placement) {
                        s.wheel_volume(delta.into());
                        return LRESULT(0);
                    }
                    // Shift scrolls the apps when more run than fit.
                    if GetKeyState(VK_SHIFT.0 as i32) >= 0 {
                        s.wheel_desktops(delta.into());
                        return LRESULT(0);
                    }
                    if s.capacity == 0 {
                        return LRESULT(0);
                    }
                    let max = s.button_count().saturating_sub(s.capacity);
                    let (scroll, rest) = logic::wheel_scroll(s.scroll, max, s.scroll_wheel + i32::from(delta));
                    s.scroll_wheel = rest;
                    if scroll == s.scroll {
                        return LRESULT(0);
                    }
                    s.scroll = scroll;
                    if s.dragging() {
                        s.drag_to(client, false);
                    } else {
                        s.hover = s.hit(client);
                        s.animate_hover();
                    }
                    s.publish_scrolled_minimize_target();
                    s.publish_rects();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    return LRESULT(0);
                }
                WM_MOUSEHWHEEL => {
                    s.hide_windows();
                    // Positive is a swipe toward the right.
                    s.wheel_desktops(-i32::from((wp.0 >> 16) as i16));
                    return LRESULT(0);
                }
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut paint);
                    if let Err(error) = s.paint(None) {
                        eprintln!("Dock paint: {error}");
                    }
                    let _ = EndPaint(hwnd, &paint);
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    s.retract();
                    s.visible = false;
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    return LRESULT(0);
                }
                WM_NCDESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// The flyout and the tooltip, which share the dock's state.
unsafe extern "system" fn popup_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if crate::flicker_log::ON && msg == WM_WINDOWPOSCHANGED {
            let which = GetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(0)) as i32;
            crate::flicker_log::moved(Some(which), lp);
        }
        if msg == WM_WINDOWPOSCHANGED && (*(lp.0 as *const WINDOWPOS)).flags.contains(SWP_HIDEWINDOW) {
            schedule_strip();
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const StateCell;
        if let Some(cell) = pointer.as_ref() {
            if cell.try_borrow_mut().is_err() {
                cell.defer_message(hwnd, msg, wp, lp);
                // DefWindowProc would destroy the window instead of our usual hide.
                if msg == WM_CLOSE {
                    return LRESULT(0);
                }
                // Validate paint / free raw input through DefWindowProc; discard stale input.
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            if msg == WM_DOCK_DRAIN {
                cell.drain();
                return LRESULT(0);
            }
        }
        let result = popup_wndproc_inner(hwnd, msg, wp, lp);
        if let Some(cell) = pointer.as_ref() {
            cell.drain();
        }
        result
    }
}

unsafe fn popup_wndproc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        if msg == WM_NCCALCSIZE && wp.0 != 0 {
            return LRESULT(0);
        }
        if msg == WM_ERASEBKGND {
            return LRESULT(1);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const StateCell;
        let Some(cell) = pointer.as_ref() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        // Known without the state, which may be busy.
        let kind = GetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(0));
        let tip = kind == Popup::Tip as isize;
        if tip {
            // Only the clock card tracks the pointer. Neither popup takes focus.
            match msg {
                WM_NCHITTEST if cell.try_borrow().is_ok_and(|s| s.card.is_some()) => return LRESULT(HTCLIENT as isize),
                WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
                WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
                _ => {}
            }
        } else if msg == WM_NCHITTEST {
            return LRESULT(HTCLIENT as isize);
        }
        let windows = kind == Popup::Windows as isize;
        if windows {
            match msg {
                // Clicks land here, but the list never takes the focus.
                WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
                WM_MOUSEMOVE => {
                    let Ok(mut s) = cell.try_borrow_mut() else {
                        return DefWindowProcW(hwnd, msg, wp, lp);
                    };
                    let mut screen = lparam_point(lp);
                    let _ = ClientToScreen(hwnd, &mut screen);
                    s.record_windows_aim(screen, Instant::now());
                    s.away = 0;
                    let _ = KillTimer(Some(s.hwnd), WINDOWS_HIDE_TIMER);
                    s.cancel_thumb_hide();
                    let hover = s.windows_hit(lp);
                    let close_hover = s.windows_close_hit(lp);
                    if s.windows_hover != hover || s.windows_close_hover != close_hover {
                        s.windows_close_hover = close_hover;
                        s.windows_hover = hover;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    track_leave(hwnd);
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    let Ok(mut s) = cell.try_borrow_mut() else {
                        return DefWindowProcW(hwnd, msg, wp, lp);
                    };
                    if let Some(cursor) = cursor_pos() {
                        s.record_windows_aim(cursor, Instant::now());
                    }
                    s.windows_hover = None;
                    s.windows_close_hover = None;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    s.leave_windows();
                    return LRESULT(0);
                }
                WM_LBUTTONUP | WM_MBUTTONUP => {
                    let Ok(mut s) = cell.try_borrow_mut() else {
                        return DefWindowProcW(hwnd, msg, wp, lp);
                    };
                    if let Some(row) = s.windows_hit(lp)
                        && let Some(&target) = s.windows_targets.get(row)
                    {
                        let can_close = s.windows_popup_closable();
                        let is_uac = !can_close;
                        if msg == WM_MBUTTONUP && !can_close {
                            return LRESULT(0);
                        }
                        let close = can_close && (msg == WM_MBUTTONUP || s.windows_close_hit(lp) == Some(row));
                        if close && s.window_list_mode == WindowListMode::Thumbnails {
                            // Keep preview strip open while closing one tile.
                        } else {
                            s.hide_windows();
                        }
                        if close {
                            if let Err(error) = open_windows::close(target) {
                                eprintln!("Dock window: {error}");
                            }
                        } else if msg == WM_LBUTTONUP {
                            record_window_focus(target);
                            if let Err(error) = s.activate_window(target, is_uac) {
                                eprintln!("Dock window: {error}");
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_SHOWWINDOW if wp.0 == 0 && !IsWindowVisible(hwnd).as_bool() => {
                    if let Ok(mut s) = cell.try_borrow_mut() {
                        s.hide_windows();
                    }
                    return LRESULT(0);
                }
                WM_DPICHANGED | WM_DISPLAYCHANGE => {
                    if let Ok(mut s) = cell.try_borrow_mut() {
                        s.hide_windows();
                    }
                    return LRESULT(0);
                }
                WM_PAINT => {
                    let Ok(mut s) = cell.try_borrow_mut() else {
                        return DefWindowProcW(hwnd, msg, wp, lp);
                    };
                    let mut paint = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut paint);
                    let icon = s
                        .windows_slot
                        .and_then(|slot| s.item_at(slot))
                        .and_then(|item| {
                            if item.is_uac {
                                return s.shield.as_ref();
                            }
                            s.icons
                                .get(&item.app.id)
                                .or_else(|| item.exe_icon.as_ref().and_then(|key| s.icons.get(key)))
                        })
                        .cloned();
                    if s.window_list_mode == WindowListMode::Thumbnails {
                        let changed = s.thumbnails.refresh_sizes();
                        if changed {
                            s.refresh_window_titles();
                        }
                    }
                    let closable = s.windows_popup_closable();
                    let State {
                        windows_renderer,
                        palette,
                        dpi,
                        windows_rows,
                        windows_hover,
                        windows_close_hover,
                        windows_targets,
                        windows_list,
                        window_list_mode,
                        thumbnails,
                        attention,
                        ..
                    } = &mut *s;
                    let style = if *window_list_mode == WindowListMode::Thumbnails {
                        render::WindowRows::Previews { thumbnails, closable }
                    } else {
                        render::WindowRows::Titles(*windows_list)
                    };
                    if let Err(error) = windows_renderer.draw_windows(
                        hwnd,
                        *dpi,
                        palette,
                        windows_rows,
                        *windows_hover,
                        *windows_close_hover,
                        style,
                        windows_targets,
                        icon.as_ref(),
                        attention,
                    ) {
                        eprintln!("Dock window list: {error}");
                    }
                    let _ = EndPaint(hwnd, &paint);
                    return LRESULT(0);
                }
                _ => return DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        let Ok(mut s) = cell.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut paint);
                let geometry = s.flyout_geometry();
                let now = s.motion_sample;
                let paint_now = Instant::now();
                let animations_enabled = s.animations_enabled;
                let held = s.held;
                let capture_card_ms = if held {
                    crate::util::perf::hook("WISP_CAPTURE_CARD_MS")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(3200)
                } else {
                    0
                };
                let State {
                    tray,
                    hidden,
                    tray_motion,
                    tray_exits,
                    palette,
                    dpi,
                    flyout_hover,
                    flyout_limit,
                    flyout_labels,
                    flyout_renderer,
                    tip_renderer,
                    tip_text,
                    desktop_pill,
                    card,
                    card_hover,
                    plugins,
                    icons,
                    ..
                } = &mut *s;
                let result = if let Some(pill) = desktop_pill.as_ref().filter(|_| tip) {
                    tip_renderer.draw_desktops(
                        hwnd,
                        *dpi,
                        palette,
                        (pill.current, pill.names.len()),
                        &pill.names[pill.current],
                    )
                } else if let Some(card) = card.as_ref().filter(|_| tip) {
                    match card {
                        Card::Clock(card) => tip_renderer.draw_card(hwnd, *dpi, palette, card, *card_hover),
                        Card::Hover(card) => {
                            let card_now = if held {
                                card.shown() + Duration::from_millis(capture_card_ms)
                            } else {
                                paint_now
                            };
                            tip_renderer.draw_hover(
                                hwnd,
                                *dpi,
                                palette,
                                card,
                                plugins,
                                icons,
                                card_now,
                                animations_enabled,
                            )
                        }
                    }
                } else if tip {
                    tip_renderer.draw_tip(hwnd, *dpi, palette, tip_text)
                } else {
                    flyout_renderer.draw_flyout(
                        hwnd,
                        &render::FlyoutFrame {
                            dpi: *dpi,
                            palette,
                            tray,
                            hidden: &hidden[..hidden.len().min(*flyout_limit)],
                            labels: flyout_labels,
                            tray_motion,
                            tray_exits,
                            hover: *flyout_hover,
                            geometry,
                            now,
                        },
                    )
                };
                if let Err(error) = result {
                    eprintln!("Dock popup paint: {error}");
                }
                let _ = EndPaint(hwnd, &paint);
                return LRESULT(0);
            }
            WM_MOUSEMOVE if tip && s.card.is_some() => {
                let _ = KillTimer(Some(s.hwnd), CARD_HIDE_TIMER);
                track_leave(hwnd);
                let (x, y) = s.client_dips(lp);
                let hover = s.card.as_ref().and_then(|card| match card {
                    Card::Clock(card) => render::card_day_at(x, y, card.days.len()),
                    Card::Hover(_) => None,
                });
                if hover != s.card_hover {
                    s.card_hover = hover;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE if tip && s.card.is_some() => {
                s.card_hover = None;
                let _ = InvalidateRect(Some(hwnd), None, false);
                SetTimer(Some(s.hwnd), CARD_HIDE_TIMER, WINDOWS_HIDE_MS, None);
                return LRESULT(0);
            }
            _ if tip => {}
            WM_MOUSEMOVE => {
                let hover = s.flyout_hit(lp);
                if s.flyout_hover != hover {
                    s.flyout_hover = hover;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                s.hover_tip(hover.map(tray::Tip::Flyout));
                track_leave(hwnd);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                s.flyout_hover = None;
                s.hover_tip(None);
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL if s.flyout_presenter.is_list() => {
                s.scroll_flyout((wp.0 >> 16) as i16, lp);
                return LRESULT(0);
            }
            WM_MBUTTONUP if s.flyout_presenter == TrayFlyoutPresenter::Grid => {}
            // A click uses an icon and closes the flyout, as on the taskbar's
            // overflow. A right-click keeps it open beside the icon's menu.
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                if let Some(position) = s.flyout_hit(lp)
                    && let Some(&index) = s.hidden.get(position)
                    && let Some(rect) = s.cell_rect(&s.flyout_geometry(), s.flyout_window_rect(), position)
                {
                    let center = POINT {
                        x: (rect.left + rect.right) / 2,
                        y: (rect.top + rect.bottom) / 2,
                    };
                    if msg == WM_RBUTTONUP {
                        let pid = s.tray[index].icon.pid;
                        if !s.start_flyout_menu(pid) {
                            // Without knowing whose menu it is, the flyout
                            // can't tell when to close; close it now.
                            s.close_flyout();
                        }
                        s.click_tray(index, Action::Menu, center);
                    } else {
                        s.close_flyout();
                        let action = if msg == WM_MBUTTONUP {
                            Action::MiddleClick
                        } else {
                            Action::Click
                        };
                        s.click_tray(index, action, center);
                    }
                }
                return LRESULT(0);
            }
            WM_FLYOUT_MENU => {
                if s.flyout_menu_event(wp.0, lp) {
                    s.close_flyout();
                }
                return LRESULT(0);
            }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
                s.close_flyout();
                return LRESULT(0);
            }
            // Closing within activation changes can reenter; close afterwards.
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE_FLYOUT, WPARAM(0), LPARAM(0));
            }
            WM_CLOSE_FLYOUT => {
                // A held demo flyout stays for its screenshot, and one beside
                // an icon's menu waits for a click elsewhere.
                if !s.held && s.flyout_menu.is_none() && GetForegroundWindow() != hwnd {
                    s.close_flyout();
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                s.close_flyout();
                return LRESULT(0);
            }
            _ => {}
        }
        drop(s);
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // Also unhooks the window list's title watcher.
        self.hide_windows();
        self.end_flyout_menu();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lift_matches_only_its_item() {
        let app = LiftId::App("app".into());
        assert!(app.lifts_app("app"));
        assert!(!app.lifts_app("other"));
        assert!(!app.lifts_part(logic::Part::Clock));

        let key = crate::plugins::SectionKey::parse("plugin:notes@wisp/main").unwrap();
        let part = LiftId::Part(logic::Part::Plugin(key, 0));
        assert!(part.lifts_part(logic::Part::Plugin(key, 0)));
        assert!(!part.lifts_part(logic::Part::Plugin(key, 1)));

        let section = LiftId::Section(logic::Section::Plugin(key));
        assert!(section.lifts_part(logic::Part::Plugin(key, 1)));
        assert!(section.lifts_section(logic::Section::Plugin(key)));
        assert!(!section.lifts_section(logic::Section::Clock));

        let group = LiftId::Section(logic::Section::Apps);
        assert!(group.lifts_section(logic::Section::Apps));
        assert!(!group.lifts_section(logic::Section::Clock));
    }

    #[test]
    fn drag_poll_settle_and_return_sample_the_same_edge() {
        for dpi in [120, 144] {
            let dock = RECT {
                left: -870,
                top: 890,
                right: -229,
                bottom: 980,
            };
            let screen = RECT {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1000,
            };
            let restored = || edge_band(dock, screen, logic::Edge::Bottom, dpi);
            let bounds = GlassBounds {
                dock,
                screen,
                band: restored(),
                dpi,
            };
            let drag_or_poll = GlassRead {
                fill: false,
                edge: true,
            };
            let settle_or_return = GlassRead { fill: true, edge: true };
            let (drag_ring, drag_band) = drag_or_poll.plan(bounds);
            let (settle_ring, settle_band) = settle_or_return.plan(bounds);
            let (_, return_band) = settle_or_return.plan(GlassBounds {
                band: restored(),
                ..bounds
            });
            assert!(drag_ring.into_iter().flatten().next().is_none());
            assert_eq!(settle_ring.into_iter().flatten().count(), 4);
            let sample = |band: crate::theme::EdgeBand| {
                let window = RECT {
                    bottom: band.rect.bottom - 40,
                    ..band.rect
                };
                crate::theme::solid_edge_scene(band, &[window], 0xFFFFFF)
            };
            let drag = sample(drag_band.unwrap());
            assert_eq!(drag, sample(settle_band.unwrap()));
            assert_eq!(drag, sample(return_band.unwrap()));
            assert!(drag.0.iter().all(|cell| cell[3] > 0.0));
            assert!(
                GlassRead {
                    fill: true,
                    edge: false
                }
                .plan(bounds)
                .1
                .is_none()
            );
        }
    }

    #[test]
    fn number_shortcuts_count_full_app_order() {
        let apps = logic::pinned_first([1, 2], (2..=10).collect(), |a, b| a == b);
        let visible = &apps[2..5];
        assert_eq!(app_slot(visible, 1), Some(&3));
        assert_eq!(app_slot(&apps, 1), Some(&1));
        assert_eq!(app_slot(&apps, 5), Some(&5));
        assert_eq!(app_slot(&apps, 10), Some(&10));
        assert_eq!(app_slot(&apps, 0), None);
        assert_eq!(app_slot(&apps, 11), None);
        assert_eq!(app_slot::<i32>(&[], 1), None);
    }

    #[test]
    fn uac_slot_has_no_app_id_key() {
        let app = super::AppEntry {
            id: "system:uac".into(),
            name: String::new(),
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            path: None,
        };
        assert_ne!(
            super::Item::new(app.clone(), false).key,
            super::Item::new(app, true).key
        );
    }

    #[test]
    fn destroyed_windows_cannot_lend_focus_history_to_reused_handles() {
        let mut recent = RecentFocus::default();
        recent.record(10);
        recent.record(20);
        for (event, object, child) in [
            (EVENT_OBJECT_HIDE, OBJID_WINDOW.0, 0),
            (EVENT_OBJECT_DESTROY, OBJID_CLIENT.0, 0),
            (EVENT_OBJECT_DESTROY, OBJID_WINDOW.0, 1),
        ] {
            recent.forget_destroyed(20, event, object, child);
            assert!(recent.get(20) > recent.get(10));
        }
        recent.forget_destroyed(20, EVENT_OBJECT_DESTROY, OBJID_WINDOW.0, 0);
        assert_eq!(recent.get(20), 0);
        assert_eq!(logic::preferred_window(&[20, 10], |hwnd| recent.get(hwnd)), Some(10));
        recent.record(20);
        assert!(recent.get(20) > recent.get(10));
    }

    #[test]
    fn shared_surface_routes_radio_and_shell_hook_messages_to_the_dock() {
        assert!(Dock::owns_message(WM_RADIOS, WPARAM(0)));
        assert!(!Dock::owns_message(WM_SHOW_NOW, WPARAM(0)));

        let hook_msg = init_shell_hook_message();
        assert_ne!(hook_msg, 0);
        assert!(Dock::owns_message(hook_msg, WPARAM(HSHELL_FLASH)));
        assert!(retain_message(hook_msg));

        // Concurrent SHELLHOOK and REFRESH_ATTENTION events for distinct windows must stay distinct,
        // while ordinary WM_REFRESH(REFRESH_WINDOWS) events coalesce under key 0.
        let mut queue = Queue::new();
        let first = LPARAM(0x1010);
        let second = LPARAM(0x2020);
        queue.push(
            (
                hook_msg,
                HSHELL_FLASH,
                message_queue_lparam_key(hook_msg, WPARAM(HSHELL_FLASH), first),
            ),
            first.0,
        );
        queue.push(
            (
                hook_msg,
                HSHELL_FLASH,
                message_queue_lparam_key(hook_msg, WPARAM(HSHELL_FLASH), second),
            ),
            second.0,
        );
        queue.push(
            (
                WM_REFRESH,
                REFRESH_ATTENTION,
                message_queue_lparam_key(WM_REFRESH, WPARAM(REFRESH_ATTENTION), first),
            ),
            0x3030,
        );
        queue.push(
            (
                WM_REFRESH,
                REFRESH_ATTENTION,
                message_queue_lparam_key(WM_REFRESH, WPARAM(REFRESH_ATTENTION), second),
            ),
            0x4040,
        );
        queue.push(
            (
                WM_REFRESH,
                REFRESH_WINDOWS,
                message_queue_lparam_key(WM_REFRESH, WPARAM(REFRESH_WINDOWS), first),
            ),
            0x5050,
        );
        queue.push(
            (
                WM_REFRESH,
                REFRESH_WINDOWS,
                message_queue_lparam_key(WM_REFRESH, WPARAM(REFRESH_WINDOWS), second),
            ),
            0x6060,
        );
        assert_eq!(queue.pop(), Some(0x1010));
        assert_eq!(queue.pop(), Some(0x2020));
        assert_eq!(queue.pop(), Some(0x3030));
        assert_eq!(queue.pop(), Some(0x4040));
        assert_eq!(queue.pop(), Some(0x6060));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn the_strip_ring_hugs_the_dock_and_stays_on_screen() {
        let screen = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let dock = RECT {
            left: 700,
            top: 990,
            right: 1220,
            bottom: 1070,
        };
        let ring: Vec<_> = strip_ring(dock, screen, 96).into_iter().flatten().collect();
        assert_eq!(ring.len(), 4);
        assert_eq!((ring[0].top, ring[0].bottom), (981, 987));
        // A dock flush with the screen's bottom has nothing below it to read.
        let flush = RECT { bottom: 1080, ..dock };
        assert_eq!(strip_ring(flush, screen, 96).into_iter().flatten().count(), 3);
    }

    #[test]
    fn the_leak_band_lies_past_the_docks_inner_edge() {
        let screen = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let dock = RECT {
            left: 600,
            top: 1000,
            right: 1300,
            bottom: 1070,
        };
        let band = edge_band(dock, screen, logic::Edge::Bottom, 96).unwrap();
        assert_eq!((band.rect.top, band.rect.bottom, band.near_first), (798, 998, false));
        let side = RECT {
            left: 0,
            top: 300,
            right: 70,
            bottom: 800,
        };
        let band = edge_band(side, screen, logic::Edge::Left, 96).unwrap();
        assert_eq!((band.rect.left, band.rect.right, band.near_first), (72, 272, true));
        let off = RECT {
            left: 0,
            top: 0,
            right: 70,
            bottom: 800,
        };
        assert!(edge_band(off, RECT { right: 70, ..screen }, logic::Edge::Left, 96).is_none());
    }

    #[test]
    fn recent_focus_caps_entries_keeps_cloaked_desktops_and_prunes_closed_windows() {
        let mut recent = RecentFocus::default();
        recent.record(0);
        assert_eq!(recent.get(0), 0);
        for hwnd in 1..=(MAX_RECENT_FOCUS as isize + 4) {
            recent.record(hwnd);
        }
        assert_eq!(recent.windows.len(), MAX_RECENT_FOCUS);
        assert_eq!(recent.get(1), 0);
        assert!(recent.get(MAX_RECENT_FOCUS as isize + 4) > recent.get(10));
        recent.record(10);
        assert!(recent.get(10) > recent.get(MAX_RECENT_FOCUS as isize + 4));
        // Cloaked windows on other virtual desktops stay live (`IsWindow`) even
        // while absent from the current desktop's `open_windows::list()`.
        recent.retain_live(|hwnd| matches!(hwnd, 10 | 20));
        assert_eq!(recent.windows.len(), 2);
        assert!(recent.get(10) > recent.get(20));
        // Recording `minimize_all_order`'s final target preserves the frontmost
        // window even after `SW_MINIMIZE` reverses initial z-order `[30, 20, 10]`.
        let mut fresh = RecentFocus::default();
        let order = logic::minimize_all_order(&[30, 20, 10], |hwnd| fresh.get(hwnd));
        assert_eq!(order, [10, 20, 30]);
        fresh.record(*order.last().unwrap());
        assert_eq!(logic::preferred_window(&[10, 20, 30], |hwnd| fresh.get(hwnd)), Some(30));
    }
}

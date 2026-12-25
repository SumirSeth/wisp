//! Launcher lifecycle, input and message loop.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::DROPEFFECT_NONE;
use windows::Win32::System::Power::*;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DragFinish, HDROP, SHDoDragDrop};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::commands::{self, Command, Commands};
use crate::config::{Config, Position, Theme};
use crate::dock::logic::Edge;
use crate::dock::space::DockSpace;
use crate::dock::{self, Dock};
use crate::drag::{self, Payload};
use crate::files::{self, FileResults, FileSearch};
use crate::history::History;
use crate::indexer::{AppEntry, IconPixels, IndexEvent, Indexer};
use crate::render::{Cover, DockPart, Frame, Renderer, SurfaceFrame, layout};
use crate::search::{self, Action, Drill, FileScope, Kind, ResultItem, Searcher};
use crate::surface::nav::{self, Direction, Rect};
use crate::surface::quick::Slot;
use crate::surface::{self, Input, Library, Widget};
use crate::taskbar::{self, Outcome, TaskbarWorker};
use crate::theme::Palette;
use crate::update_notice;
use crate::{hotkey, launch, system, tray, util};

use crate::messages::{
    WM_APP_COMMANDS, WM_APP_FILES, WM_APP_FRAME, WM_APP_INDEX, WM_APP_NOW_LEVEL, WM_APP_PREVIEW, WM_APP_QUIT,
    WM_APP_RELOAD, WM_APP_SHOW, WM_DOCK_NUMBER, WM_DOCK_SPACE_PLACED, WM_LAUNCHER_BEHIND, WM_PLUGIN_RESULTS,
};

/// Drives the scripted capture of the dock and the launcher.
#[path = "app/capture.rs"]
mod capture;
#[path = "app/keyword.rs"]
mod keyword;
#[path = "app/preview.rs"]
mod preview;
const CLASS_NAME: PCWSTR = crate::channel::LAUNCHER_CLASS;
const HOTKEY_ID: i32 = 1;
const DOCK_HOTKEY_ID: i32 = 2;
/// Plugin shortcuts take IDs from here, in registration order.
const PLUGIN_HOTKEY_ID: i32 = 1000;

struct PluginHotkey {
    id: i32,
    plugin: crate::plugins::Id,
    shortcut: u8,
}
/// How far left of a slider's track, in DIPs, a press still grabs it.
const SLIDER_GRAB: f32 = 8.0;
/// How far a notch of the wheel scrolls a surface, in DIPs.
const SURFACE_NOTCH: f32 = 48.0;
const CARET_TIMER: usize = 1;
/// Reads the state again while a surface is open, so it stays live.
const SURFACE_TIMER: usize = 2;
const SURFACE_REFRESH_MS: u32 = 1000;
/// Checks whether the user is done with a taskbar shown from the dock.
const PEEK_TIMER: usize = 3;
/// Tries again to hide the taskbar after a failure. At sign-in Explorer may
/// not have finished creating it.
const TASKBAR_TIMER: usize = 4;
const TASKBAR_RETRY_MS: u32 = 2000;
/// Looks for a preview that has not said it is on screen: its word can
/// come before its window, or not at all.
const PREVIEW_TIMER: usize = 6;
const PREVIEW_READY_MS: u32 = 100;
/// How many such looks before Wisp gives a preview up.
const PREVIEW_WAITS: u8 = 50;
/// How many before a window that never said so counts as on screen.
const PREVIEW_UNSAID: u8 = 10;
/// How far inside the preview the launcher's window sits beneath it, in DIPs.
const PREVIEW_TUCK: f32 = 12.0;
/// Watches where the focus is while the preview has it.
const FOCUS_TIMER: usize = 7;
const PLUGIN_QUERY_TIMER: usize = 9;
const PLUGIN_OPEN_TIMER: usize = 10;
/// Tries again to reinstall the Win key hook once a held Win is released.
const WIN_KEY_TIMER: usize = 11;
const WIN_KEY_MS: u32 = 1000;
const WIN_KEY_ATTEMPTS: u32 = 10;
const FOCUS_MS: u32 = 60;
const TASKBAR_ATTEMPTS: u32 = 5;
/// File results shown after apps, and for a query that starts with `?`.
const MIXED_FILE_RESULTS: usize = 5;
const ONLY_FILE_RESULTS: usize = 30;
const RESCAN_AFTER: Duration = Duration::from_secs(120);
const PLACEHOLDER: &str = "Search apps and files, or try wifi, vol, time";

/// Rows that fit in `available` DIPs below the query box, always at least one.
fn fit_rows(available: f32) -> usize {
    ((available - layout::height(1)) / layout::ROW_H).max(0.0) as usize + 1
}

/// A side launcher's window: pinned to the dock's edge and centered down the
/// work area at its tallest `height`, so the query box stays put while
/// results come and go.
fn side_launcher_rect(edge: Edge, work: RECT, margin: i32, width: i32, height: i32) -> RECT {
    let left = match edge {
        Edge::Left => work.left + margin,
        Edge::Right => work.right - margin - width,
        Edge::Bottom => work.left + (work.right - work.left - width) / 2,
    };
    let height = height.min(work.bottom - work.top - 2 * margin).max(1);
    let top = (work.top + (work.bottom - work.top - height) / 2).max(work.top + margin);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Space below the launcher at the bottom of the screen, in DIPs. Matches the
/// dock's margin so the query box covers the dock.
const BOTTOM_MARGIN: f32 = 4.0;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Messages that arrived while the launcher was borrowed, posted again once it's free.
type PendingMessages = crate::deferred::Queue<(u32, usize, isize), (HWND, u32, WPARAM, LPARAM)>;

thread_local! {
    static LAUNCHER: RefCell<Option<Launcher>> = const { RefCell::new(None) };
    static PENDING_MESSAGES: RefCell<PendingMessages> = RefCell::new(crate::deferred::Queue::new());
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
    static PACER: RefCell<Option<Pacer>> = const { RefCell::new(None) };
}

/// The frame pacing thread posts WM_APP_FRAME once per display refresh
/// while `active`, and only one at a time: `pending` is cleared as each
/// frame is handled, also inside a menu's or a drag's modal loop.
struct Pacer {
    active: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    thread: std::thread::Thread,
}

/// Starts frames for an animation that just began.
fn request_frames() {
    PACER.with(|pacer| {
        if let Some(pacer) = pacer.borrow().as_ref() {
            pacer.active.store(true, Ordering::Release);
            pacer.thread.unpark();
        }
    });
}

/// Keeps frames coming while anything animates, and stops them after.
fn sync_frames() {
    let animating = with_launcher(|l| {
        l.morph.is_some()
            || l.glass_fade.is_some()
            || l.highlight.is_some()
            || l.rows_shift.is_some()
            || l.arrival.is_some()
            || l.surface.as_ref().is_some_and(|s| s.slides.iter().any(Option::is_some))
            || l.dock.as_ref().is_some_and(Dock::animating)
            || l.preview_shape.as_ref().is_some_and(preview::host::Shape::animating)
    })
    .unwrap_or(false);
    PACER.with(|pacer| {
        if let Some(pacer) = pacer.borrow().as_ref() {
            pacer.active.store(animating, Ordering::Release);
            if animating {
                pacer.thread.unpark();
            }
        }
    });
}

/// Returns `None` if the launcher is already borrowed. Windows can send
/// reentrant messages during `ShowWindow` or a modal `ShellExecuteEx` call;
/// `wndproc` queues those in `PENDING_MESSAGES` and they are posted again
/// once the outer handler releases the borrow.
fn with_launcher<R>(f: impl FnOnce(&mut Launcher) -> R) -> Option<R> {
    let result = LAUNCHER.with(|cell| cell.try_borrow_mut().ok().and_then(|mut l| l.as_mut().map(f)));
    if result.is_some() {
        replay_pending_messages();
    }
    result
}

pub fn update_state() -> update_notice::State {
    LAUNCHER.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|l| l.as_ref().map(|l| l.updates.state.clone()))
            .unwrap_or_default()
    })
}

pub(crate) fn plugin_failures() -> std::collections::BTreeMap<crate::plugins::Id, crate::plugins::Status> {
    LAUNCHER.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|l| l.as_ref()?.dock.as_ref().map(Dock::plugin_failures))
            .unwrap_or_default()
    })
}

/// Runs `f`, or posts the message again once the launcher is free.
fn with_launcher_or_requeue(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, f: impl FnOnce(&mut Launcher)) {
    if with_launcher(f).is_none() {
        let lp_key = dock::message_queue_lparam_key(msg, wparam, lparam);
        PENDING_MESSAGES.with(|q| {
            q.borrow_mut()
                .push((msg, wparam.0, lp_key), (hwnd, msg, wparam, lparam))
        });
    }
}

pub fn run() -> Result<()> {
    let _trace = util::perf::Session::new();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    // Each of these opens Settings, on the page the arguments name.
    let opens_settings = flag("--settings") || flag("--welcome") || flag("--whats-new") || flag("--page");

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ole = drag::Ole::new()?;
        let _radio_runtime = commands::radio::UiRuntime::new()?;

        // The mutex limits Wisp to one running instance.
        struct Instance(windows::Win32::Foundation::HANDLE);
        impl Drop for Instance {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _mutex = Instance(CreateMutexW(None, true, crate::channel::INSTANCE_MUTEX)?);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if flag("--check-updates-now") {
                // The installer will post its request to the existing launcher.
                return Ok(());
            }
            // Wait up to 3 s for a starting instance to create its window.
            for _ in 0..30 {
                if let Ok(existing) = FindWindowW(CLASS_NAME, PCWSTR::null()) {
                    if opens_settings
                        && let Ok(exe) = std::env::current_exe()
                        && !crate::migration::same_install_window(
                            existing,
                            exe.parent().unwrap_or(std::path::Path::new("")),
                        )
                    {
                        return Err(windows::core::Error::new(
                            E_FAIL,
                            "Wisp is running from another folder. Quit that copy before opening this installation.",
                        ));
                    }
                    let mut pid = 0;
                    GetWindowThreadProcessId(existing, Some(&mut pid));
                    let _ = AllowSetForegroundWindow(pid);
                    let msg = if flag("--quit") {
                        WM_APP_QUIT
                    } else if opens_settings {
                        crate::channel::NATIVE_SETTINGS_MESSAGE
                    } else {
                        WM_APP_SHOW
                    };
                    let _ = PostMessageW(
                        Some(existing),
                        msg,
                        WPARAM(crate::native_settings::page_arg(&args)),
                        LPARAM(0),
                    );
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            return Err(windows::core::Error::new(
                E_FAIL,
                "Wisp is running, but its launcher window was not found within 3 s.",
            ));
        }
        if flag("--quit") {
            return Ok(());
        }

        let renderer = Renderer::new()?;
        let system_dpi = GetDpiForSystem();
        let instance = GetModuleHandleW(None)?;
        // build.rs embeds the icon as resource ID 1.
        let load_icon = |metric| -> Result<HICON> {
            let size = GetSystemMetricsForDpi(metric, system_dpi);
            let icon = LoadImageW(
                Some(instance.into()),
                PCWSTR(1 as _),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )?;
            Ok(HICON(icon.0))
        };
        let small_icon = load_icon(SM_CXSMICON)?;
        let large_icon = load_icon(SM_CXICON)?;

        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: large_icon,
            hIconSm: small_icon,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS_NAME,
            &HSTRING::from(crate::channel::NAME),
            WS_POPUP | WS_CAPTION,
            0,
            0,
            100,
            100,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        // Apply WM_NCCALCSIZE before the first draw to remove the visible frame.
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )?;

        // Config::load creates the config on first run.
        let first_run = !Config::path().exists();
        if let Err(error) = Config::adopt_defaults() {
            eprintln!("New defaults: {error}");
        }
        let (config, config_error) = Config::load();
        let (events_tx, events_rx) = channel();
        let (files_tx, files_rx) = channel();
        // Icons are drawn at 32 DIPs; extract them at the system DPI's pixel size.
        let icon_size = (32 * system_dpi as i32 + 95) / 96;
        let (commands, command_events) = Commands::spawn(hwnd, WM_APP_COMMANDS, icon_size);
        let launcher = Launcher {
            hwnd,
            config,
            config_mtime: Config::modified(),
            registered_hotkey: None,
            registered_dock_hotkey: None,
            plugin_hotkeys: Vec::new(),
            dock_locked: false,
            win_key_hook: None,
            win_key_attempts: 0,
            explorer_tray: crate::tray_host::explorer_tray(),
            tray_icon: small_icon,
            palette: Palette::new(true, true),
            base_palette: Palette::new(true, true),
            glass_fade: None,
            behind: crate::theme::Behind::any(),
            behind_reader: Default::default(),
            dark: true,
            material: None,
            renderer,
            dpi: system_dpi,
            position: (0, 0),
            launcher_width: layout::WIDTH,
            rows_that_fit: usize::MAX,
            visible: false,
            editor: crate::editor::Editor::default(),
            searcher: Searcher::new(),
            updates: update_notice::Checks::new(util::data_dir().join("update.toml")),
            results: Vec::new(),
            base_results: Vec::new(),
            file_results: Vec::new(),
            file_query: None,
            selection_moved: false,
            selected: 0,
            preview: None,
            preview_host: None,
            preview_shape: None,
            preview_focused: false,
            scroll: 0,
            caret_visible: true,
            last_mouse: None,
            result_press: None,
            drag_consumed: false,
            slider_drag: None,
            wheel: Wheel::default(),
            apps: Vec::new(),
            icons: HashMap::new(),
            history: History::load(),
            indexer: Indexer::spawn(hwnd, WM_APP_INDEX, events_tx, icon_size),
            index_events: events_rx,
            file_search: FileSearch::spawn(hwnd, WM_APP_FILES, files_tx, icon_size),
            file_events: files_rx,
            last_scan: Instant::now(),
            launcher_plugins: Vec::new(),
            plugin_query: None,
            plugin_rows: Vec::new(),
            plugin_global: None,
            plugin_next_id: 0,
            commands,
            command_events,
            command_state: commands::State::default(),
            list: None,
            armed: None,
            scope: None,
            surfaces: Library::load(),
            surface_errors: Vec::new(),
            surface: None,
            radios: surface::radios::Panel::default(),
            commands_sent: 0,
            commands_ran: 0,
            taskbar: None,
            taskbar_failures: 0,
            dock_space: None,
            pending_dock_space: None,
            minimize_hook: None,
            dock: None,
            morph: None,
            highlight: None,
            rows_shift: None,
            arrival: None,
            morphed: false,
            animations_enabled: !crate::motion::reduced(),
            outline: None,
            previous_foreground: HWND::default(),
            previous_target: None,
        };
        LAUNCHER.with(|cell| *cell.borrow_mut() = Some(launcher));
        with_launcher(|l| {
            {
                let _span = util::perf::Span::new("start");
                l.start();
            }
            l.updates.configure(l.hwnd, l.config.check_for_updates);
            capture::start(l);
            if let Some(error) = config_error {
                tray::notify(l.hwnd, "Wisp config", &error, true);
            }
            l.updates.notify(l.hwnd);
            crate::install::standalone::repair_startup();
            // A scripted run keeps to its scenario: no What's New window.
            if !capture::active() {
                crate::whats_new_seen::startup(l.hwnd, first_run);
            }
            if opens_settings {
                let _ = PostMessageW(
                    Some(l.hwnd),
                    crate::channel::NATIVE_SETTINGS_MESSAGE,
                    WPARAM(crate::native_settings::page_arg(&args)),
                    LPARAM(0),
                );
            } else if flag("--show") {
                l.show();
            } else if first_run && let Err(error) = launch::settings(true) {
                // Onboarding is optional. Without the settings app, Wisp starts as usual.
                tray::notify(l.hwnd, "Could not open Settings", &error.message(), true);
            }
        });

        util::perf::event("ready");
        let active = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let frame_active = active.clone();
        let frame_pending = pending.clone();
        let frame_alive = alive.clone();
        let window = hwnd.0 as usize;
        let pacing = std::thread::spawn(move || {
            while frame_alive.load(Ordering::Acquire) {
                if !frame_active.load(Ordering::Acquire) {
                    std::thread::park();
                    continue;
                }
                // Without composition to wait for, such as with the display
                // off, keep roughly its pace instead of spinning.
                if windows::Win32::Graphics::Dwm::DwmFlush().is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(16));
                }
                if !frame_pending.swap(true, Ordering::AcqRel) {
                    let _ = PostMessageW(Some(HWND(window as _)), WM_APP_FRAME, WPARAM(0), LPARAM(0));
                }
            }
        });
        PACER.with(|pacer| {
            *pacer.borrow_mut() = Some(Pacer {
                active: active.clone(),
                pending: pending.clone(),
                thread: pacing.thread().clone(),
            })
        });
        let mut msg = MSG::default();
        loop {
            sync_frames();
            let next = {
                let _span = util::perf::Span::new("ui_get_message");
                GetMessageW(&mut msg, None, 0, 0).0
            };
            if next <= 0 {
                break;
            }
            match msg.message {
                WM_TIMER => util::perf::event("ui_timer"),
                WM_PAINT => util::perf::event("ui_paint"),
                _ => {}
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        PACER.with(|pacer| pacer.borrow_mut().take());
        alive.store(false, Ordering::Release);
        pacing.thread().unpark();
        let _ = pacing.join();
        {
            let _span = util::perf::Span::new("quit_launcher");
            LAUNCHER.with(|cell| cell.borrow_mut().take());
        }
        util::perf::event("quit_com");
    }
    // After COM and OLE are released, which can wait as well.
    util::perf::event("quit_done");
    Ok(())
}

struct Launcher {
    hwnd: HWND,
    config: Config,
    config_mtime: Option<SystemTime>,
    /// Registered shortcut; may differ from `config.hotkey` if registration fails.
    registered_hotkey: Option<String>,
    /// Registered dock lock shortcut; may differ from `config.dock_hotkey` if registration fails.
    registered_dock_hotkey: Option<String>,
    /// Registered plugin shortcuts, in `RegisterHotKey` ID order.
    plugin_hotkeys: Vec<PluginHotkey>,
    /// The dock is locked hidden by its shortcut. Kept here so a rebuilt dock
    /// stays locked, and only while a dock shortcut can unlock it.
    dock_locked: bool,
    win_key_hook: Option<crate::win_key::Hook>,
    /// Tries left while a held Win puts off a new hook.
    win_key_attempts: u32,
    /// Explorer's tray window when the Win key hook last restarted. Our own
    /// tray host broadcasts `TaskbarCreated` too, without a new Explorer.
    explorer_tray: Option<(HWND, u32)>,
    tray_icon: HICON,
    palette: Palette,
    /// The palette before what is behind the launcher fitted it.
    base_palette: Palette,
    glass_fade: Option<crate::theme::GlassFade>,
    behind: crate::theme::Behind,
    behind_reader: crate::theme::BehindReader,
    dark: bool,
    material: Option<crate::theme::MaterialKey>,
    renderer: Renderer,
    dpi: u32,
    /// Screen coordinates of the launcher's left edge and its top edge, or its
    /// bottom edge at the bottom of the screen, in physical pixels.
    position: (i32, i32),
    launcher_width: f32,
    /// Number of results that fit in the current monitor's work area.
    rows_that_fit: usize,
    visible: bool,

    editor: crate::editor::Editor,
    searcher: Searcher,
    updates: update_notice::Checks,
    /// What the launcher shows: `base_results` with `file_results` inserted
    /// before the web search result.
    results: Vec<ResultItem>,
    /// Results computed on the UI thread: apps, calculator, URL, command, web search.
    base_results: Vec<ResultItem>,
    /// File search results, which arrive later from the file search worker.
    file_results: Vec<ResultItem>,
    /// The file query sent to the worker, if the current query searches files.
    file_query: Option<FileQuery>,
    selected: usize,
    selection_moved: bool,
    preview: Option<PreviewSession>,
    /// qlite's side of a preview shown in Wisp's frame, made at the first preview.
    preview_host: Option<preview::host::Host>,
    /// The launcher's window as that preview's frame, while it shows.
    preview_shape: Option<preview::host::Shape>,
    /// The focus is in that preview rather than the launcher.
    preview_focused: bool,
    scroll: usize,
    caret_visible: bool,
    /// Last cursor position in screen pixels, independent of the launcher layout.
    last_mouse: Option<(i32, i32)>,
    result_press: Option<ResultPress>,
    drag_consumed: bool,
    /// The id of the surface slider held under the mouse button, and the
    /// value last sent for it.
    slider_drag: Option<(String, Option<u32>)>,
    wheel: Wheel,

    apps: Vec<AppEntry>,
    icons: HashMap<String, Arc<IconPixels>>,
    history: History,
    indexer: Indexer,
    index_events: Receiver<IndexEvent>,
    file_search: FileSearch,
    file_events: Receiver<FileResults>,
    last_scan: Instant,

    /// Plugins that can answer launcher queries, from enabled manifests.
    launcher_plugins: Vec<crate::plugins::LauncherPlugin>,
    /// The launcher query sent to plugins, if any.
    plugin_query: Option<PluginQuery>,
    /// Plugin rows for that query, in arrival order.
    plugin_rows: Vec<PluginRow>,
    /// The query ID waiting for the global-plugin stability timer.
    plugin_global: Option<wisp_plugin_api::Number>,
    plugin_next_id: u64,

    commands: Commands,
    command_events: Receiver<commands::Event>,
    command_state: commands::State,
    /// The items of the open list, such as Wi-Fi networks. `None` while loading.
    list: Option<Vec<ResultItem>>,
    /// A command waiting for a second Enter, such as Restart.
    armed: Option<Command>,
    /// The list Tab opened, if any.
    scope: Option<Scope>,

    surfaces: Library,
    /// Problems with the user's surface files that the user has been told about.
    surface_errors: Vec<String>,
    surface: Option<OpenSurface>,
    radios: surface::radios::Panel,
    /// Commands sent to the worker. State read before the worker ran all of
    /// them would undo changes the launcher already shows.
    commands_sent: u64,
    commands_ran: u64,

    /// Hides the Windows taskbar while `hide_taskbar` is on.
    taskbar: Option<TaskbarWorker>,
    /// Failed attempts to hide or restore the taskbar since the config changed.
    taskbar_failures: u32,
    /// Room kept for a dock that stays visible.
    dock_space: Option<DockSpace>,
    pending_dock_space: Option<DockSpace>,
    minimize_hook: Option<crate::minimize::Hook>,
    dock: Option<Dock>,
    morph: Option<Morph>,
    /// How far the highlight still is from the selected row, in DIPs.
    highlight: Option<crate::motion::Tween>,
    /// Brings in a panel, or the results after one, over 0 to 1.
    arrival: Option<crate::motion::Tween>,
    /// How far the rows still are from their places after a scroll, in DIPs.
    rows_shift: Option<crate::motion::Tween>,
    morphed: bool,
    /// Read again each time the launcher opens: Windows' broadcast of the
    /// change doesn't get past `theme::filter_broadcast`.
    animations_enabled: bool,
    outline: Option<RECT>,
    previous_foreground: HWND,
    previous_target: Option<commands::open_windows::Target>,
}

struct PreviewSession {
    selection: Option<String>,
}

#[derive(PartialEq, Eq)]
enum HideReason {
    Dismissed,
    FocusLost,
}

struct Morph {
    path: crate::morph::Path,
    /// When the cross-fade began.
    start: Instant,
    /// When the window set out from `from`: later than `start` once a new
    /// height came in along the way.
    left: Instant,
    opening: bool,
    from_opacity: f32,
    /// The cross-fade as of the last frame, so its bounds and its fades come
    /// from one reading of the clock: 0 is the dock, 1 the launcher.
    opacity: f32,
    /// The speed the cross-fade began with.
    momentum: crate::morph::Momentum,
}

impl Morph {
    fn new(from: RECT, to: RECT, opening: bool, from_opacity: f32, momentum: crate::morph::Momentum) -> Self {
        let now = Instant::now();
        Self {
            path: crate::morph::Path { from, to, momentum },
            start: now,
            left: now,
            opening,
            from_opacity,
            opacity: from_opacity,
            momentum,
        }
    }

    /// Heads for `target` from where the window is, `outline`. Only the size
    /// sets out anew: swapping the target late in the ease-out would jump
    /// most of the way to it, and the cross-fade keeps its own time.
    fn retarget(&mut self, outline: Option<RECT>, target: RECT) {
        if !self.opening || self.path.to == target {
            return;
        }
        self.path = crate::morph::Path {
            from: outline.unwrap_or(self.path.from),
            to: target,
            momentum: self.momentum(),
        };
        self.left = Instant::now();
    }

    fn momentum(&self) -> crate::morph::Momentum {
        let now = Instant::now();
        let faded = crate::motion::elapsed_ms(self.start, now);
        let mut momentum = self
            .path
            .momentum_at(crate::motion::elapsed_ms(self.left, now), self.opening);
        momentum.fade = self.opacity_at(faded + 1.0) - self.opacity_at(faded);
        momentum
    }

    /// Where the window is in the frame shown `at`.
    fn place(&self, at: Instant, animated: bool) -> RECT {
        let ms = match capture::fixed_morph() {
            Some(value) => value * crate::morph::duration(self.opening),
            None if animated => crate::motion::elapsed_ms(self.left, at),
            None => return self.path.to,
        };
        self.path.at(ms, self.opening)
    }

    /// 0 is the dock, 1 the launcher.
    fn opacity(&self) -> f32 {
        self.opacity
    }

    fn opacity_at(&self, ms: f32) -> f32 {
        let target = if self.opening { 1.0 } else { 0.0 };
        crate::morph::faded(self.from_opacity, target, ms, self.opening, self.momentum)
    }

    /// The cross-fade in the frame shown `at`.
    fn fade(&self, at: Instant, animated: bool) -> f32 {
        let length = crate::morph::duration(self.opening);
        self.opacity_at(match capture::fixed_morph() {
            Some(value) => value * length,
            None if animated => crate::motion::elapsed_ms(self.start, at),
            None => length,
        })
    }

    /// Where the morph is in the frame shown `at`. Not `animated`, it is over
    /// as it begins.
    fn clock(&self, at: Instant, animated: bool) -> crate::morph::Clock {
        if let Some(value) = capture::fixed_morph() {
            let elapsed = value * crate::morph::duration(self.opening);
            return crate::morph::clock(elapsed, elapsed, self.opening);
        }
        if !animated {
            return crate::morph::Clock::END;
        }
        let since = |start| crate::motion::elapsed_ms(start, at);
        crate::morph::clock(since(self.start), since(self.left), self.opening)
    }
}

/// A surface shown instead of the results. The query filters its widgets.
struct OpenSurface {
    live: Option<NowNotifications>,
    slides: [Option<Slide>; 2],
    /// Index into `Launcher::surfaces`.
    index: usize,
    parent: Option<usize>,
    parent_focus: Option<String>,
    /// The Now panel's height, for its submenus, which keep it. Worked out
    /// with the widgets: every paint and every mouse move asks for it.
    now_height: Option<f32>,
    widgets: Vec<Widget>,
    rects: Vec<Rect>,
    focus: usize,
    /// The cursor inside the focused widget, such as an output device.
    stop: usize,
    scroll: f32,
    /// The query before the surface opened. Leaving it restores the query.
    query: String,
}

const NOW_SLIDERS: [Slot; 2] = [Slot::Volume, Slot::Brightness];
const BRIGHTNESS_GUID: windows::core::GUID = windows::core::GUID::from_u128(0x8ffee2c6_2d01_46be_adb9_398addc5b4ff);

struct NowNotifications(Option<HPOWERNOTIFY>);

impl Drop for NowNotifications {
    fn drop(&mut self) {
        commands::audio::notify_now_level_changes(HWND::default());
        if let Some(notification) = self.0 {
            let _ = unsafe { UnregisterPowerSettingNotification(notification) };
        }
    }
}

#[derive(Clone, Copy)]
struct Slide(crate::motion::Tween);

impl Slide {
    fn position(self, now: Instant) -> f32 {
        self.0.value(now)
    }

    fn done(self, now: Instant) -> bool {
        self.0.done(now)
    }

    fn retarget(active: Option<Self>, from: u32, to: u32, now: Instant) -> Self {
        let from = active.map_or(from as f32, |slide| slide.position(now));
        Self(crate::motion::Tween::new(
            now,
            from,
            to as f32,
            crate::motion::QUICK,
            crate::motion::Curve::Enter,
        ))
    }
}

/// Wheel travel waiting to add up to a whole step. A precision touchpad sends
/// many deltas far smaller than a mouse wheel's notch, and a fast wheel sends
/// several notches in one message.
#[derive(Default)]
struct Wheel {
    /// In `WHEEL_DELTA`ths of a step.
    rest: i32,
}

impl Wheel {
    /// Adds `delta` and returns the whole steps it completes, positive away
    /// from the user, where `per_notch` steps make up one notch. Turning the
    /// wheel back starts over, so the leftover never works against the turn.
    fn steps(&mut self, delta: i32, per_notch: i32) -> i32 {
        const NOTCH: i32 = WHEEL_DELTA as i32;
        let travel = delta * per_notch;
        if (self.rest < 0) != (travel < 0) {
            self.rest = 0;
        }
        self.rest += travel;
        let steps = self.rest / NOTCH;
        self.rest %= NOTCH;
        steps
    }
}

fn outside_updates(ran: u64, sent: u64, dragging: bool) -> bool {
    ran >= sent && !dragging
}

/// The parameters and generation of the active file search.
struct FileQuery {
    id: u64,
    text: String,
    limit: usize,
}

impl FileQuery {
    fn matches(&self, text: &str, limit: usize) -> bool {
        self.text == text && self.limit == limit
    }

    fn accepts(&self, id: u64) -> bool {
        self.id == id
    }
}

/// Results join the list within this long after the keystroke; later ones go
/// to the bottom so they never move the selected row.
const PLUGIN_EARLY: Duration = Duration::from_millis(100);
/// Global plugins are asked once typing pauses for this long.
const PLUGIN_STABLE_MS: u32 = 30;

/// The launcher query plugins are answering.
struct PluginQuery {
    id: wisp_plugin_api::Number,
    /// The full query text, before any keyword.
    text: String,
    started: Instant,
    keyword: Option<KeywordMode>,
    /// Plugins already asked for this query.
    asked: std::collections::BTreeSet<crate::plugins::Id>,
    /// Plugins that said they have no more results.
    done: std::collections::BTreeSet<crate::plugins::Id>,
    /// The companion connection whose rows each plugin's rows came from.
    epochs: std::collections::BTreeMap<crate::plugins::Id, u64>,
}

struct KeywordMode {
    plugin: crate::plugins::Id,
    first_batch: keyword::FirstBatch,
}

/// One plugin row and whether it made the early deadline.
struct PluginRow {
    item: ResultItem,
    early: bool,
}

/// Whether a row that arrived at `now` joins the list above the late rows.
fn plugin_early(started: Instant, now: Instant) -> bool {
    now.duration_since(started) <= PLUGIN_EARLY
}

struct ResultPress {
    point: (i32, i32),
    item: ResultItem,
    waiting_query: Option<wisp_plugin_api::Number>,
    drag: Option<Payload>,
}

/// A list that Tab opens on a result, filtered by the query.
struct Scope {
    /// Shown before the query.
    title: String,
    drill: Option<Drill>,
    /// The result's actions, when `drill` is `None`.
    actions: Vec<ResultItem>,
    /// The query before Tab. Leaving the list restores it.
    query: String,
}

/// The release notes of a version on GitHub.
/// A known bang wins over the `w ` window prefix: `w !yt cats` searches
/// YouTube. Everything else that starts with `w ` lists windows.
fn bang_beats_window_prefix(query: &str, bangs: &[crate::bangs::Bang]) -> bool {
    commands::is_window_query(query) && crate::bangs::find(query, bangs).is_some()
}

fn release_notes(version: &str) -> String {
    format!("https://github.com/SumirSeth/wisp/releases/tag/v{version}")
}

impl Launcher {
    fn start(&mut self) {
        self.sync_shell();
        self.apply_theme();
        self.set_collapsed_style(true);
        if self.unified() {
            self.paint();
        }
        // Windows needs the tray icon before it can show notifications.
        tray::add(self.hwnd, self.tray_icon, &self.tooltip());
        // Unlocking is a free signal to reinstall a Win key hook Windows dropped.
        unsafe {
            let _ = WTSRegisterSessionNotification(self.hwnd, NOTIFY_FOR_THIS_SESSION);
        }
        if !capture::active() {
            self.sync_win_key(true);
        }
        if !capture::active() || util::perf::hook_on("WISP_CAPTURE_HOTKEY") {
            self.register_dock_hotkey(true);
            self.register_hotkey(true);
        }
        preview::host::reclaim();
        preview::look_for_previewer();
        self.indexer.rescan();
        self.commands.refresh();
        self.last_scan = Instant::now();
    }

    fn tooltip(&self) -> String {
        if self.config.win_key && self.win_key_hook.is_some() {
            return format!("{} (Win)", crate::channel::NAME);
        }
        match &self.registered_hotkey {
            Some(hotkey) => format!("{} ({hotkey})", crate::channel::NAME),
            None => format!("{} (no shortcut)", crate::channel::NAME),
        }
    }

    /// Tries to restore the previous shortcut if the new shortcut cannot be
    /// registered, so an invalid config does not disable access to the launcher.
    fn register_hotkey(&mut self, report_errors: bool) {
        // The Win key replaces the shortcut, which stays saved for when it's off.
        // If the Win key can't be watched, keep the shortcut so Wisp stays reachable.
        if self.config.win_key && self.win_key_hook.is_some() {
            if self.registered_hotkey.take().is_some() {
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
                }
            }
            tray::set_tip(self.hwnd, &self.tooltip());
            return;
        }
        if self.registered_hotkey.as_deref() == Some(self.config.hotkey.as_str()) {
            return;
        }
        let wanted = match hotkey::parse(&self.config.hotkey) {
            Ok(hotkey) => hotkey,
            Err(error) => {
                if report_errors {
                    tray::notify(self.hwnd, "Wisp config", &error, true);
                }
                return;
            }
        };
        let hwnd = self.hwnd;
        let register =
            |hk: &hotkey::Hotkey| unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, hk.modifiers, hk.vk).is_ok() };

        let previous = self.registered_hotkey.take();
        if previous.is_some() {
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
            }
        }
        if register(&wanted) {
            self.registered_hotkey = Some(self.config.hotkey.clone());
        } else {
            if let Some(previous) = previous
                && hotkey::parse(&previous).is_ok_and(|hk| register(&hk))
            {
                self.registered_hotkey = Some(previous);
            }
            if report_errors {
                let message = format!(
                    "Windows could not register {}. Another app may use it. Change \"hotkey\" in the config.",
                    self.config.hotkey
                );
                tray::notify(hwnd, "Could not register shortcut", &message, true);
            }
        }
        tray::set_tip(hwnd, &self.tooltip());
    }

    /// Registers the shortcuts of enabled plugins that have a usable key.
    /// Rebuilt whole: a disabled plugin, changed key, or new conflict lets go.
    fn register_plugin_shortcuts(&mut self, report_errors: bool) {
        for entry in std::mem::take(&mut self.plugin_hotkeys) {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), entry.id);
            }
        }
        if capture::active() || !self.config.dock || crate::plugins::disabled() {
            return;
        }
        let data = crate::util::data_path();
        let packages: Vec<(crate::plugins::Id, Vec<crate::plugins::shortcuts::Shortcut>)> =
            crate::plugins::enabled_ids(&self.config.plugins)
                .filter_map(|id| {
                    crate::plugins::shortcuts(&data, id)
                        .ok()
                        .map(|shortcuts| (id, shortcuts))
                })
                .collect();
        if packages.is_empty() {
            return;
        }
        let declared: Vec<_> = packages
            .iter()
            .map(|(id, shortcuts)| (*id, shortcuts.as_slice()))
            .collect();
        let assigned = crate::plugins::shortcuts::assign(
            declared,
            &self.config.plugins,
            &self.config.plugin_shortcuts,
            &[self.config.hotkey.as_str(), self.config.dock_hotkey.as_str()],
            self.config.win_number_keys,
        );
        let mut id = PLUGIN_HOTKEY_ID;
        for shortcut in assigned
            .iter()
            .filter(|shortcut| shortcut.enabled && shortcut.problem.is_none() && !shortcut.spec.is_empty())
        {
            let Ok(hotkey) = hotkey::parse(&shortcut.spec) else {
                continue;
            };
            if unsafe { RegisterHotKey(Some(self.hwnd), id, hotkey.modifiers, hotkey.vk).is_ok() } {
                self.plugin_hotkeys.push(PluginHotkey {
                    id,
                    plugin: shortcut.plugin,
                    shortcut: shortcut.index,
                });
                id += 1;
            } else if report_errors {
                tray::notify(
                    self.hwnd,
                    "Could not register shortcut",
                    &format!("{} is used by another app.", shortcut.spec),
                    true,
                );
            }
        }
    }

    /// Delivers a plugin shortcut press. True even when its plugin is not running,
    /// so the press never opens the launcher instead.
    fn activate_plugin_shortcut(&mut self, id: i32) -> bool {
        let Some(entry) = self.plugin_hotkeys.iter().find(|entry| entry.id == id) else {
            return false;
        };
        if let Some(dock) = &self.dock {
            dock.plugin_shortcut(entry.plugin, entry.shortcut);
        }
        true
    }

    /// Registers the dock lock shortcut. Runs before `register_hotkey`, so a
    /// dock shortcut that now clashes lets go of the launcher's. With no dock
    /// shortcut registered, the dock unlocks, since nothing else could.
    fn register_dock_hotkey(&mut self, report_errors: bool) {
        self.try_register_dock_hotkey(report_errors);
        if self.registered_dock_hotkey.is_none() {
            self.set_dock_locked(false);
        }
    }

    fn try_register_dock_hotkey(&mut self, report_errors: bool) {
        let hwnd = self.hwnd;
        let unregister = |registered: &mut Option<String>| {
            if registered.take().is_some() {
                unsafe {
                    let _ = UnregisterHotKey(Some(hwnd), DOCK_HOTKEY_ID);
                }
            }
        };
        let spec = self.config.dock_hotkey.trim();
        if !self.config.dock || spec.is_empty() {
            unregister(&mut self.registered_dock_hotkey);
            return;
        }
        if let Some(clash) = hotkey::dock_clash(spec, &self.config.hotkey, self.config.win_number_keys) {
            unregister(&mut self.registered_dock_hotkey);
            if report_errors {
                tray::notify(hwnd, "Dock lock shortcut is off", &clash, true);
            }
            return;
        }
        if self.registered_dock_hotkey.as_deref() == Some(spec) {
            return;
        }
        let wanted = match hotkey::parse(spec) {
            Ok(hotkey) => hotkey,
            Err(error) => {
                unregister(&mut self.registered_dock_hotkey);
                if report_errors {
                    tray::notify(hwnd, "Wisp config", &error, true);
                }
                return;
            }
        };
        let register =
            |hk: &hotkey::Hotkey| unsafe { RegisterHotKey(Some(hwnd), DOCK_HOTKEY_ID, hk.modifiers, hk.vk).is_ok() };

        let previous = self.registered_dock_hotkey.take();
        if previous.is_some() {
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), DOCK_HOTKEY_ID);
            }
        }
        if register(&wanted) {
            self.registered_dock_hotkey = Some(spec.to_owned());
        } else {
            // The previous one still unlocks the dock, unless it now clashes.
            if let Some(previous) = previous
                && hotkey::dock_clash(&previous, &self.config.hotkey, self.config.win_number_keys).is_none()
                && hotkey::parse(&previous).is_ok_and(|hk| register(&hk))
            {
                self.registered_dock_hotkey = Some(previous);
            }
            if report_errors {
                let message = format!(
                    "Windows could not register {spec}. Another app may use it. Change \"dock_hotkey\" in the config."
                );
                tray::notify(hwnd, "Could not register shortcut", &message, true);
            }
        }
    }

    fn toggle_dock_lock(&mut self) {
        self.reload_config_if_changed();
        if self.registered_dock_hotkey.is_some() && self.dock.is_some() {
            self.set_dock_locked(!self.dock_locked);
        }
    }

    /// Locks the dock hidden or unlocks it. A locked dock keeps no screen space.
    fn set_dock_locked(&mut self, locked: bool) {
        if self.dock_locked == locked {
            return;
        }
        self.dock_locked = locked;
        if let Some(dock) = &mut self.dock {
            dock.set_locked(locked);
        }
        self.sync_reserve();
    }

    fn sync_win_key(&mut self, report_errors: bool) {
        let options = (self.config.win_key, self.config.win_number_keys);
        if self.win_key_hook.as_ref().is_some_and(|hook| hook.options != options) {
            self.win_key_hook = None;
        }
        if (options.0 || options.1) && self.win_key_hook.is_none() && !capture::active() {
            match crate::win_key::Hook::install(self.hwnd, WM_HOTKEY, options) {
                Ok(hook) => self.win_key_hook = Some(hook),
                Err(error) if report_errors => {
                    tray::notify(self.hwnd, "Could not enable Win key", &error.to_string(), true)
                }
                Err(_) => {}
            }
            tray::set_tip(self.hwnd, &self.tooltip());
        }
    }

    /// Reinstalls the Win key hook after the desktop changed. Windows silently
    /// removes a low-level hook that misses its timeout, and nothing tells the
    /// app, so a fresh hook is the only way back. A held Win keeps its chord,
    /// and a timer tries again for a few seconds.
    fn restart_win_key(&mut self) {
        self.win_key_attempts = WIN_KEY_ATTEMPTS;
        self.try_win_key();
    }

    fn try_win_key(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), WIN_KEY_TIMER);
        }
        let wanted = self.config.win_key || self.config.win_number_keys;
        let held = unsafe { GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0 };
        if !held {
            self.win_key_hook = None;
            self.sync_win_key(false);
        }
        let done = !wanted || !held && self.win_key_hook.is_some();
        if done && let Some(explorer) = crate::tray_host::explorer_tray() {
            self.explorer_tray = Some(explorer);
        }
        if !done && self.win_key_attempts > 0 {
            self.win_key_attempts -= 1;
            unsafe {
                SetTimer(Some(self.hwnd), WIN_KEY_TIMER, WIN_KEY_MS, None);
            }
        }
    }

    fn reload_config_if_changed(&mut self) {
        // show() also checks config, so protect ownership changes on that path.
        if self
            .dock
            .as_ref()
            .is_some_and(|dock| dock.defer_owner_message("reload_owner", WM_APP_RELOAD, WPARAM(0), LPARAM(0)))
        {
            return;
        }
        let _span = util::perf::Span::new("config");
        let mtime = Config::modified();
        if mtime == self.config_mtime {
            return;
        }
        let (config, warning) = match Config::read() {
            Ok(loaded) => loaded,
            // Another program is still saving the file: read it again on the next check.
            Err(error) if error.retry => return,
            Err(error) => {
                // Keep the last valid config so a read or parse error does not change it.
                self.config_mtime = mtime;
                tray::notify(self.hwnd, "Wisp config", &error.message, true);
                return;
            }
        };
        self.config_mtime = mtime;
        // One value that cannot be used falls back to its default; the rest applies.
        if let Some(warning) = warning {
            tray::notify(self.hwnd, "Wisp config", &warning, true);
        }
        let file_search_changed = config.file_search != self.config.file_search
            || config.file_search_everything != self.config.file_search_everything
            || config.file_search_exclude != self.config.file_search_exclude;
        self.config = config;
        self.updates.configure(self.hwnd, self.config.check_for_updates);
        self.taskbar_failures = 0;
        self.sync_shell();
        self.apply_theme();
        self.sync_win_key(true);
        self.register_dock_hotkey(true);
        self.register_hotkey(true);
        // A plugin may take over a shortcut the launcher or dock just let go.
        self.register_plugin_shortcuts(false);
        // Search files again with the new settings.
        if file_search_changed {
            self.clear_file_query();
            if self.visible {
                self.update_results();
            }
        }
    }

    /// Hides or restores the Windows taskbar and creates or removes the dock
    /// to match the config.
    fn sync_shell(&mut self) {
        self.register_plugin_shortcuts(false);
        let side = Edge::parse(&self.config.dock_edge).vertical();
        let needs_minimize_hook = self.config.dock;
        if !needs_minimize_hook && let Some(hook) = self.minimize_hook.take() {
            crate::minimize::clear();
            hook.close();
        }
        self.sync_taskbar();
        // A bottom launcher draws the dock inside itself. Down a side it does
        // too, wherever `position` puts the results, so it can grow from there.
        let shared = self.config.position == Position::Bottom || side;
        let mut plugins = None;
        if let Some(dock) = &mut self.dock
            && dock.shared() != shared
        {
            if self.config.dock {
                plugins = Some(dock.take_plugins());
            }
            self.drop_dock();
        }
        if !self.config.dock {
            self.drop_dock();
            self.launcher_plugins.clear();
            self.clear_plugin_query();
            self.sync_reserve();
            return;
        }
        if self.dock.is_none() {
            match if shared {
                Dock::on_surface(self.hwnd)
            } else {
                Dock::new(self.hwnd)
            } {
                Ok(mut dock) => {
                    if let Some(plugins) = plugins {
                        dock.restore_plugins(plugins);
                    }
                    self.dock = Some(dock);
                    crate::theme::follow_dock_glass(self.hwnd, WM_LAUNCHER_BEHIND);
                }
                Err(e) => {
                    tray::notify(self.hwnd, "Could not show the dock", &e.message(), true);
                    return;
                }
            }
        }
        if let Some(dock) = &mut self.dock {
            // Before `configure`, which would otherwise show a dock that stays visible.
            dock.set_locked(self.dock_locked);
            dock.set_apps(&self.apps, &self.icons);
            dock.apply_theme(self.dark, self.config.backdrop, self.config.dock_tint());
            dock.configure(&dock::DockConfig::from(&self.config));
            // Notification icons need a home while the taskbar is hidden.
            dock.set_tray(self.taskbar.as_ref().is_some_and(TaskbarWorker::is_active));
            if self.visible { dock.hide() } else { dock.show() }
        }
        self.sync_launcher_plugins();
        self.sync_reserve();
        if needs_minimize_hook && self.minimize_hook.is_none() {
            match crate::minimize::Hook::start() {
                Ok(hook) => self.minimize_hook = Some(hook),
                Err(error) => eprintln!("could not start the minimize animation hook: {error}"),
            }
        }
    }

    /// A dock on the launcher's window leaves its last frame there, so the
    /// window is hidden too unless the launcher is open.
    fn drop_dock(&mut self) {
        if self.dock.take().is_some_and(|dock| dock.shared()) && !self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    /// Keeps maximized windows above a dock that stays visible while the
    /// taskbar is hidden. A shown taskbar keeps its own space.
    fn sync_reserve(&mut self) {
        let hidden = self.taskbar.as_ref().is_some_and(TaskbarWorker::is_active);
        let wanted = hidden && self.dock.as_ref().is_some_and(Dock::stays_visible);
        let edge = self.dock.as_ref().map_or(Edge::Bottom, Dock::edge);
        let reserved_extent = self
            .dock
            .as_ref()
            .map_or(dock::DEFAULT_RESERVED_EXTENT, Dock::reserved_extent);
        // Before the space exists, so a re-hide while Windows places it
        // cannot take the dock's strip back.
        if wanted && let Some(hider) = &self.taskbar {
            hider.keep_edge(edge, true);
        }
        if !wanted {
            self.pending_dock_space = None;
            self.dock_space = None;
        } else {
            if self
                .pending_dock_space
                .as_ref()
                .is_some_and(|space| space.edge() != edge)
            {
                self.pending_dock_space = None;
            }
            if let Some(space) = self.pending_dock_space.as_ref().or(self.dock_space.as_ref())
                && space.edge() == edge
            {
                // The taskbar hider may have just changed the work area.
                space.set_extent(reserved_extent);
                space.check();
            } else {
                let replacing = self.dock_space.is_some();
                match DockSpace::new(
                    edge,
                    reserved_extent,
                    (replacing || edge.vertical()).then_some(self.hwnd),
                ) {
                    Ok(space) if replacing => self.pending_dock_space = Some(space),
                    Ok(space) => self.dock_space = Some(space),
                    Err(e) => eprintln!("could not keep space for the dock: {e}"),
                }
            }
        }
        if let Some(hider) = &self.taskbar {
            let requested = self.pending_dock_space.as_ref().or(self.dock_space.as_ref());
            hider.keep_edge(edge, requested.is_some_and(|space| space.edge() == edge));
        }
    }

    fn dock_space_placed(&mut self, hwnd: WPARAM) {
        if self.pending_dock_space.as_ref().is_some_and(|space| space.placed(hwnd)) {
            // Only release the old strip after Explorer places the new one.
            self.dock_space = self.pending_dock_space.take();
        }
        if self.dock_space.as_ref().is_some_and(|space| space.placed(hwnd))
            && let Some(dock) = &mut self.dock
        {
            dock.refresh();
        }
    }

    /// Shows the Windows taskbar for a moment, from the dock's chevron menu.
    fn peek_taskbar(&mut self) {
        let Some(hider) = &self.taskbar else { return };
        hider.peek();
        if !hider.is_peeking() {
            return;
        }
        // The dock would cover the taskbar.
        if let Some(dock) = &mut self.dock {
            dock.hide();
        }
        unsafe {
            SetTimer(Some(self.hwnd), PEEK_TIMER, 250, None);
        }
    }

    fn peek_tick(&mut self) {
        match &self.taskbar {
            // The answer arrives as an `Outcome::PeekTick`.
            Some(hider) => hider.peek_tick(),
            None => self.peek_done(),
        }
    }

    fn peek_done(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PEEK_TIMER);
        }
        if let Some(dock) = &mut self.dock
            && !self.visible
        {
            dock.show();
        }
    }

    /// Hides or restores the taskbar to match the config, or hides it again.
    /// Only the taskbar and the dock's notification area change here, so a
    /// retry cannot touch the launcher or the dock's visibility.
    fn sync_taskbar(&mut self) {
        let autohide = (self.config.dock && self.config.dock_autohide).then(|| taskbar::AutohideDock {
            edge: Edge::parse(&self.config.dock_edge),
            screen: dock::ScreenChoice::parse(&self.config.dock_screen),
        });
        if let Err(e) = TaskbarWorker::configure(&mut self.taskbar, self.hwnd, self.config.hide_taskbar, autohide) {
            self.taskbar_failed(&e);
        }
        self.sync_tray();
    }

    /// Notification icons need a home in the dock while the taskbar is hidden.
    fn sync_tray(&mut self) {
        let active = self.taskbar.as_ref().is_some_and(TaskbarWorker::is_active);
        if let Some(dock) = &mut self.dock {
            dock.set_tray(active);
        }
    }

    /// Takes in what the taskbar thread did since the last call.
    fn drain_taskbar_results(&mut self) {
        let Some(hider) = &self.taskbar else { return };
        let active = hider.is_active();
        let mut shown = false;
        for outcome in hider.drain() {
            match outcome {
                Outcome::Applied { message, result } => match result {
                    // A later failure gets its retries again, but only once the
                    // taskbar is really hidden: a failed restore also lands here.
                    Ok(changed) if message.is_none() || changed && self.config.hide_taskbar && active => {
                        self.taskbar_failures = 0;
                        shown |= message == Some(taskbar::WM_TASKBAR_SHOW);
                    }
                    Ok(_) => {}
                    Err(failure) => self.taskbar_failed(&(&failure).into()),
                },
                Outcome::Peeked(Err(failure)) => eprintln!("could not show the taskbar: {failure:?}"),
                // Auto-hide keeps a shown taskbar collapsed until it has the focus.
                // Only this thread, which took the click, may give it the focus.
                Outcome::Peeked(Ok(())) => unsafe {
                    if let Ok(bar) = FindWindowW(w!("Shell_TrayWnd"), None) {
                        let _ = SetForegroundWindow(bar);
                    }
                },
                Outcome::PeekTick(Ok(false)) => {}
                Outcome::PeekTick(result) => {
                    if let Err(failure) = result {
                        eprintln!("could not hide the taskbar: {failure:?}");
                    }
                    self.peek_done();
                }
            }
        }
        self.sync_tray();
        // Explorer restarting or the hider reclaiming space can take the
        // dock's space away.
        self.sync_reserve();
        // Re-hiding and reclaiming space can change Explorer's z-order. Don't
        // wait for the tray host's periodic check.
        if shown && let Some(dock) = &self.dock {
            dock.outrank_tray();
        }
    }

    /// Retries quietly every 2 seconds. Only the last failure is reported, by
    /// which time the tray icon exists to show the notification.
    fn taskbar_failed(&mut self, error: &windows::core::Error) {
        eprintln!("could not change the taskbar: {error}");
        self.taskbar_failures += 1;
        if self.taskbar_failures < TASKBAR_ATTEMPTS {
            unsafe {
                SetTimer(Some(self.hwnd), TASKBAR_TIMER, TASKBAR_RETRY_MS, None);
            }
        } else if self.taskbar_failures == TASKBAR_ATTEMPTS {
            tray::notify(self.hwnd, "Could not change the taskbar", &error.message(), true);
        }
    }

    /// Hides the taskbar again after Explorer or Windows shows it.
    fn on_taskbar_message(&mut self, msg: u32) {
        match &self.taskbar {
            // `drain_taskbar_results` follows up once the hider is done.
            Some(hider) => hider.on_message(msg),
            None => self.sync_reserve(),
        }
    }

    fn update_dock_apps(&mut self) {
        if let Some(dock) = &mut self.dock {
            dock.set_apps(&self.apps, &self.icons);
        }
    }

    /// Follows Windows' animation setting while something runs: when it turns
    /// off, everything lands at once and asks for no more frames.
    fn sync_motion(&mut self) {
        let enabled = !crate::motion::reduced();
        if enabled == self.animations_enabled {
            return;
        }
        self.animations_enabled = enabled;
        if enabled {
            return;
        }
        if let Some(open) = &mut self.surface {
            open.slides = [None; 2];
        }
        if self.morph.is_some() {
            self.step_morph();
        }
    }

    fn apply_theme(&mut self) {
        if self.morph.is_some() {
            return;
        }
        let dark = match self.config.theme {
            Theme::Dark => true,
            Theme::Light => false,
            Theme::System => !system::system_uses_light_theme(),
        };
        self.dark = dark;
        crate::theme::set_highlight(self.config.highlight());
        crate::theme::set_transparency(self.config.transparency);
        let tint = self.config.dock_tint();
        if let Some(dock) = &mut self.dock {
            dock.apply_theme(dark, self.config.backdrop, tint);
        }
        self.apply_material();
    }

    fn apply_material(&mut self) {
        let tint = self.config.dock_tint();
        let key = crate::theme::MaterialKey::new(self.dark, self.config.backdrop, tint);
        if self.material == Some(key) {
            return;
        }
        self.material = Some(key);
        // Use the dock's persistent material and color in either launcher placement.
        self.base_palette = crate::theme::apply_backdrop(self.hwnd, self.dark, self.config.backdrop, true, tint);
        self.glass_fade = None;
        self.palette = self.fitted_palette();
        self.invalidate();
    }

    /// The dock's settled glass, or the glass fitted here with no dock, as
    /// solid as a list of small text needs over what is behind it.
    fn fitted_palette(&self) -> Palette {
        let Some(material) = self.material else {
            return self.base_palette;
        };
        let glass = crate::theme::dock_palette(material).unwrap_or_else(|| {
            crate::theme::fitted(
                &self.base_palette,
                &self.behind,
                material,
                !self.dark && self.palette.text.r > 0.5,
            )
        });
        crate::theme::launcher_palette(&glass, material, &self.behind)
    }

    /// Steps the glass's fade, and returns whether there is one to draw. A
    /// morph's own frames step it instead.
    fn step_glass(&mut self) -> bool {
        if self.morph.is_some() {
            return false;
        }
        let Some(fade) = &self.glass_fade else {
            return false;
        };
        let (palette, done) = fade.at(crate::frame::shown_at());
        self.palette = palette;
        if done {
            self.glass_fade = None;
        }
        true
    }

    /// Fits the launcher to the latest reading of the screen behind it, or
    /// to the dock's glass once that changed.
    fn take_behind(&mut self) {
        let _span = util::perf::Span::new("launcher_fit");
        // On the way back to the dock the glass follows the dock's.
        if self.morph.as_ref().is_some_and(|morph| !morph.opening) {
            return;
        }
        if let Some(behind) = self.behind_reader.take() {
            self.behind_reader.recycle(std::mem::replace(&mut self.behind, behind));
        }
        let target = self.fitted_palette();
        if target == self.glass_fade.as_ref().map_or(self.palette, |fade| *fade.to()) {
            return;
        }
        // One that has barely left the dock eases from the dock's glass anyway.
        const BARELY: f32 = 0.35;
        let leaving = self.morph.as_ref().is_some_and(|morph| morph.opacity() < BARELY);
        if self.visible && !leaving && crate::theme::animations_enabled() {
            self.glass_fade = Some(crate::theme::GlassFade::new(self.palette, target));
            request_frames();
        } else {
            self.glass_fade = None;
            self.palette = target;
            if self.visible {
                self.invalidate();
            }
        }
    }

    /// Reads what the launcher may cover before it does, at its full height:
    /// one glass then suits it however far the results make it grow.
    fn read_behind(&mut self) {
        if crate::theme::contrast_mode() == "auto" && self.material.is_some_and(|material| material.adaptive_glass()) {
            let full = layout::LIST_TOP + self.list_rows() as f32 * layout::ROW_H + layout::LIST_PAD;
            let rect = self.rect_of_height(full.max(self.window_h()));
            self.behind_reader.read(rect, self.hwnd, WM_LAUNCHER_BEHIND);
        }
    }

    fn toggle(&mut self) {
        if self.preview_focused && self.preview_shape.is_some() {
            // The hotkey from inside the preview comes back to the launcher.
            self.take_focus();
        } else if self.visible {
            self.hide()
        } else {
            self.show()
        }
    }

    fn take_focus(&self) {
        // Windows lets the keyboard be taken from the preview by its own thread.
        if let Some(window) = self.preview_shape.as_ref().and_then(|shape| shape.window.as_ref()) {
            window.give_focus(self.hwnd);
        }
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// The launcher is no longer the active window. Into its preview the
    /// focus may go: the preview is used there, and the launcher stays.
    fn focus_lost(&mut self) {
        let foreground = unsafe { GetForegroundWindow() };
        let Some(window) = self.preview_shape.as_ref().and_then(|shape| shape.window.as_ref()) else {
            return self.hide_with_reason(HideReason::FocusLost);
        };
        // Windows may not have named the new window yet: then the timer asks.
        if foreground.is_invalid() || foreground == self.hwnd || window.owns(foreground) {
            self.preview_focused = true;
            unsafe {
                SetTimer(Some(self.hwnd), FOCUS_TIMER, FOCUS_MS, None);
            }
        } else {
            self.hide_with_reason(HideReason::FocusLost);
        }
    }

    /// While the focus is in the preview: has it gone on elsewhere?
    fn watch_focus(&mut self) {
        let foreground = unsafe { GetForegroundWindow() };
        let inside = self
            .preview_shape
            .as_ref()
            .and_then(|shape| shape.window.as_ref())
            .is_some_and(|window| window.owns(foreground));
        if foreground.is_invalid() {
            return;
        }
        // The keyboard stays the launcher's: its keys work whatever was clicked.
        if inside {
            return self.take_focus();
        }
        self.preview_focused = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), FOCUS_TIMER);
        }
        if foreground != self.hwnd {
            self.hide_with_reason(HideReason::FocusLost);
        }
    }

    fn show(&mut self) {
        let _span = util::perf::Span::new("show");
        util::perf::input("show_to_content");
        self.reload_config_if_changed();
        if !capture::active() || util::perf::hook_on("WISP_CAPTURE_HOTKEY") {
            self.register_dock_hotkey(false);
            self.register_hotkey(false);
        }
        self.commands.refresh();
        self.animations_enabled = !crate::motion::reduced();
        self.armed = None;
        self.leave_scope();
        self.radios.close();
        if let Some(open) = self.surface.take() {
            self.editor.set_text(&open.query);
            unsafe {
                let _ = KillTimer(Some(self.hwnd), SURFACE_TIMER);
            }
        }
        self.load_surfaces();
        if self.last_scan.elapsed() > RESCAN_AFTER {
            self.indexer.rescan();
            self.last_scan = Instant::now();
        }
        let should_morph =
            self.unified() && (self.morph.is_some() || self.dock.as_ref().is_some_and(Dock::mostly_visible));
        if should_morph
            && self.morph.is_none()
            && !self.visible
            && let Some(palette) = self.dock.as_ref().and_then(Dock::painted_palette)
        {
            self.palette = palette;
        }
        self.morphed = should_morph;
        let from = if self.unified() {
            let rect = self.outline.unwrap_or_else(|| self.current_rect());
            let suspended = self.dock.as_mut().unwrap().suspend();
            should_morph.then_some(if self.morph.is_some() || self.visible {
                rect
            } else {
                suspended
            })
        } else {
            None
        };
        let opacity = self.morph_opacity();
        if self.morph.is_none() {
            self.outline = None;
        }
        let reopened = self.morph.is_some();
        // Holds the target while the results settle; `begin_morph` starts it.
        let momentum = self.morph.as_ref().map(Morph::momentum).unwrap_or_default();
        self.morph = from.map(|rect| Morph::new(rect, rect, true, opacity, momentum));
        if !self.visible {
            self.previous_foreground = unsafe { GetForegroundWindow() };
            self.previous_target = commands::open_windows::Target::capture(self.previous_foreground);
        }
        // Selecting the previous query lets the user replace it by typing.
        self.editor.select_all();
        self.update_results();
        self.place_on_active_monitor();
        if let Some(from) = from {
            self.begin_morph(from, self.launcher_rect(), true, opacity);
        }
        self.last_mouse = cursor_pos();
        self.wheel = Wheel::default();
        if !self.visible {
            if !should_morph || reopened {
                self.take_behind();
            }
            // One that is still closing covers what there is to read.
            if !reopened {
                self.read_behind();
            }
        }
        self.visible = true;
        // The launcher takes the dock's place while it is open.
        if let Some(dock) = &mut self.dock
            && !dock.shared()
        {
            dock.hide();
        }
        self.set_collapsed_style(false);
        unsafe {
            let _ = ShowWindow(self.hwnd, if capture::active() { SW_SHOWNOACTIVATE } else { SW_SHOW });
            if !capture::active() {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
            // DWM acrylic uses non-client activation as well as foreground state.
            if GetForegroundWindow() == self.hwnd {
                SendMessageW(self.hwnd, WM_NCACTIVATE, Some(WPARAM(1)), Some(LPARAM(-1)));
            }
        }
        self.restart_caret();
        self.paint();
    }

    fn hide(&mut self) {
        self.hide_with_reason(HideReason::Dismissed);
    }

    fn hide_with_reason(&mut self, reason: HideReason) {
        // Hiding mid-press: the button-up may never come, so give the mouse back.
        if self.result_press.take().is_some() | self.slider_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        if !self.visible {
            return;
        }
        if !self.drop_preview() && self.preview.is_some() && reason == HideReason::Dismissed {
            preview::Message::Close.send("", None);
        }
        let opacity = self.morph_opacity();
        self.trim_file_icons();
        self.clear_plugin_query();
        self.visible = false;
        self.glass_fade = None;
        // Ready by the next open.
        preview::look_for_previewer();
        if let Some(open) = &mut self.surface {
            open.live = None;
            open.slides = [None; 2];
        }
        self.radios.close();
        if self.morphed
            && !self.dock_locked
            && self.unified()
            && !self.taskbar.as_ref().is_some_and(TaskbarWorker::is_peeking)
        {
            let to = self.dock.as_ref().unwrap().resting_rect();
            let from = self.outline.unwrap_or_else(|| self.current_rect());
            self.set_collapsed_style(true);
            unsafe {
                if !capture::active() && GetForegroundWindow() == self.hwnd && !self.previous_foreground.is_invalid() {
                    let _ = SetForegroundWindow(self.previous_foreground);
                }
                let _ = KillTimer(Some(self.hwnd), CARET_TIMER);
                let _ = KillTimer(Some(self.hwnd), SURFACE_TIMER);
            }
            // Last: without animations this ends the morph at once, and the
            // dock should resume with the previous app in front again.
            self.begin_morph(from, to, false, opacity);
            // Keep the window below the preview until the dock takes it back.
            self.preview = None;
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), CARET_TIMER);
            let _ = KillTimer(Some(self.hwnd), SURFACE_TIMER);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        if self.preview.take().is_some() && self.unified() {
            // The dock's placement keeps the window's current z-order.
            self.set_topmost(true);
        }
        self.morph = None;
        self.outline = None;
        self.apply_theme();
        self.set_collapsed_style(true);
        if let Some(dock) = &mut self.dock
            && !self.taskbar.as_ref().is_some_and(TaskbarWorker::is_peeking)
        {
            dock.show();
        }
    }

    /// Uses the monitor under the cursor, or the dock's chosen screen when the
    /// launcher grows out of the dock. Reduces the result count and keeps the
    /// launcher inside the work area. Beside a side dock it is centered down
    /// the screen.
    fn place_on_active_monitor(&mut self) {
        let edge = self.dock_edge();
        let side = self.unified() && edge.vertical();
        let work = unsafe {
            let dock_screen = if side {
                dock::fixed_screen()
            } else {
                dock::chosen_screen().filter(|_| self.unified())
            };
            let monitor = match dock_screen {
                Some(bounds) => MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST),
                None => {
                    let mut cursor = POINT::default();
                    let _ = GetCursorPos(&mut cursor);
                    MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)
                }
            };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(monitor, &mut info);
            // Use the target monitor's DPI before moving the launcher there.
            let (mut dpi_x, mut dpi_y) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            self.set_dpi(
                crate::util::perf::hook("DOCK_DEMO_DPI")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(dpi_x),
            );
            if self.unified() && !side {
                info.rcMonitor
            } else {
                info.rcWork
            }
        };

        let margin = self.px(16.0);
        let width = if side {
            self.px(layout::WIDTH).min((work.right - work.left).max(1))
        } else {
            self.px(layout::WIDTH)
        };
        self.launcher_width = if side {
            width as f32 * 96.0 / self.dpi as f32
        } else {
            layout::WIDTH
        };
        let left = work.left + (work.right - work.left - width) / 2;
        if side {
            // Placed from the selected monitor, not the dock's cached HWND
            // rectangle, which may still belong to another display.
            let dock_margin = self.px(dock::margin(&self.config));
            let inset = dock_margin.min((work.right - work.left - width).max(0));
            let tallest = self.px(layout::height(self.config.max_results));
            let rect = side_launcher_rect(edge, work, inset, width, tallest);
            self.rows_that_fit = fit_rows((work.bottom - inset - rect.top) as f32 * 96.0 / self.dpi as f32);
            // The query box sits at the top and results grow down from it.
            self.position = (rect.left, rect.top);
        } else if self.bottom() {
            // The query box covers the dock's spot, and results grow upward.
            let bottom = work.bottom
                - self.px(if self.unified() {
                    dock::margin(&self.config)
                } else {
                    BOTTOM_MARGIN
                });
            let available = (bottom - margin - work.top) as f32 * 96.0 / self.dpi as f32;
            self.rows_that_fit = fit_rows(available);
            self.position = (left, bottom);
        } else {
            let full_height = self.px(layout::height(self.config.max_results));
            let top = (work.top + (work.bottom - work.top) / 4)
                .min(work.bottom - margin - full_height)
                .max(work.top + margin);
            let available = (work.bottom - margin - top) as f32 * 96.0 / self.dpi as f32;
            self.rows_that_fit = fit_rows(available);
            self.position = (left, top);
        }
        self.apply_size();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
        self.renderer.set_dpi(dpi);
    }

    fn on_dpi_changed(&mut self, dpi: u32) {
        if dpi != self.dpi {
            self.set_dpi(dpi);
            // A morph can't go on at the old scale: end it where it was heading.
            self.finish_morph();
            self.outline = None;
            self.apply_theme();
            if self.visible {
                self.place_on_active_monitor();
                self.invalidate();
            } else if let Some(dock) = &mut self.dock {
                dock.refresh();
            }
        }
    }

    /// The query box sits at the bottom of the screen and results stack upward.
    /// Beside a side dock the query box is at the top instead.
    fn bottom(&self) -> bool {
        self.config.position == Position::Bottom && !self.side_dock()
    }

    /// The launcher's height in DIPs. Surfaces reserve their widget budget,
    /// and so does search away from the dock; beside it, search uses only
    /// its populated rows and their section headers.
    fn window_h(&self) -> f32 {
        if self.surface.is_some() {
            layout::LIST_TOP + self.view_height() + layout::LIST_PAD
        } else {
            self.search_height(&self.visible_sections())
        }
    }

    fn search_height(&self, sections: &[u8]) -> f32 {
        if self.unified() {
            layout::list_height(sections)
        } else if self.results.is_empty() {
            layout::height(0)
        } else {
            layout::height(self.list_rows())
        }
    }

    /// The section of each of `rows` results from `from`, for their headers.
    /// A scoped list, such as Wi-Fi networks, is one list without sections.
    fn sections(&self, from: usize, rows: usize) -> impl Iterator<Item = u8> {
        let scoped = self.scope.is_some() || self.keyword_mode().is_some();
        self.results
            .iter()
            .skip(from)
            .take(rows)
            .map(move |r| if scoped { 0 } else { r.kind.section() })
    }

    /// The results that fit from `from`, headers included, in the room of
    /// `list_rows` plain rows.
    fn rows_from(&self, from: usize) -> usize {
        let room = self.list_rows() as f32 * layout::ROW_H;
        layout::rows_that_fit(self.sections(from, self.list_rows()), room)
    }

    /// Whether this launcher opens beside a dock down a screen side.
    fn side_dock(&self) -> bool {
        self.dock
            .as_ref()
            .is_some_and(|dock| dock.shared() && dock.edge().vertical())
    }

    /// The edge the dock this launcher grows from sits on.
    fn dock_edge(&self) -> Edge {
        self.dock.as_ref().map_or(Edge::Bottom, Dock::edge)
    }

    fn px(&self, dips: f32) -> i32 {
        (dips * self.dpi as f32 / 96.0).round() as i32
    }

    fn list_rows(&self) -> usize {
        self.config.max_results.min(self.rows_that_fit)
    }

    fn visible_rows(&self) -> usize {
        self.rows_from(self.scroll)
    }

    fn visible_sections(&self) -> Vec<u8> {
        self.sections(self.scroll, self.visible_rows()).collect()
    }

    fn apply_size(&mut self) {
        // The preview's frame has the window: it takes its size back after.
        if self.preview_shape.is_some() {
            return;
        }
        let target = self.launcher_rect();
        if let Some(morph) = &mut self.morph {
            morph.retarget(self.outline, target);
            return;
        }
        if self.unified()
            && self.visible
            && let Some(outline) = self.outline.filter(|outline| *outline != target)
        {
            self.begin_morph(outline, target, true, 1.0);
        } else {
            self.set_bounds(target);
            self.outline = Some(target);
        }
    }

    fn unified(&self) -> bool {
        self.dock.as_ref().is_some_and(Dock::shared)
    }

    fn launcher_rect(&self) -> RECT {
        self.rect_of_height(self.window_h())
    }

    fn rect_of_height(&self, height: f32) -> RECT {
        let width = self.px(self.launcher_width);
        let height = self.px(height);
        let top = if self.bottom() {
            self.position.1 - height
        } else {
            self.position.1
        };
        RECT {
            left: self.position.0,
            top,
            right: self.position.0 + width,
            bottom: top + height,
        }
    }

    fn current_rect(&self) -> RECT {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rect);
        }
        rect
    }

    fn set_bounds(&mut self, rect: RECT) {
        self.place_bounds(rect, true);
    }

    /// `raise` also brings the window above other topmost ones. The frames of
    /// a morph skip that: its first frame did it.
    fn place_bounds(&mut self, rect: RECT, raise: bool) {
        let _span = util::perf::Span::new("bounds");
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let mut flags = SWP_NOACTIVATE;
        if self.preview.is_some() {
            flags |= SWP_NOZORDER;
        }
        if !raise {
            // A morph frame draws the whole window next, so Windows
            // needn't keep, erase or repaint the old pixels.
            flags |= SWP_NOZORDER | SWP_NOCOPYBITS | SWP_NOREDRAW | SWP_DEFERERASE;
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), rect.left, rect.top, width, height, flags);
        }
        self.renderer.resize(width.max(1) as u32, height.max(1) as u32);
        // The dock tells other apps where its icons are once the morph ends.
        if self.morph.is_some()
            && let Some(dock) = &mut self.dock
        {
            dock.surface_rect(rect, false);
        }
    }

    fn set_topmost(&self, topmost: bool) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    fn set_collapsed_style(&self, collapsed: bool) {
        if !self.unified() && collapsed {
            return;
        }
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(
                self.hwnd,
                GWL_EXSTYLE,
                if collapsed {
                    style | WS_EX_NOACTIVATE.0 as isize
                } else {
                    style & !(WS_EX_NOACTIVATE.0 as isize)
                },
            );
        }
    }

    fn morph_opacity(&self) -> f32 {
        self.morph
            .as_ref()
            .map_or(if self.visible { 1.0 } else { 0.0 }, Morph::opacity)
    }

    fn begin_morph(&mut self, from: RECT, to: RECT, opening: bool, from_opacity: f32) {
        util::perf::event("morph_begin");
        crate::flicker_log::note(
            crate::flicker_log::Event::Morph,
            [
                i32::from(opening),
                from.right - from.left,
                from.bottom - from.top,
                to.right - to.left,
                to.bottom - to.top,
            ],
        );
        // The live blur stays on while the window grows or shrinks: plain
        // composition blur keeps up with the resize, so the surface looks the
        // same in motion as at rest.
        let momentum = self.morph.as_ref().map(Morph::momentum).unwrap_or_default();
        self.morph = Some(Morph::new(from, to, opening, from_opacity, momentum));
        self.outline = Some(from);
        self.set_bounds(from);
        if self.animations_enabled {
            request_frames();
        } else {
            // No frames to wait for: this one step lands on the target.
            self.step_morph();
        }
    }

    /// Ends the morph. After a closing one the window is the dock's again, at
    /// its resting place.
    fn finish_morph(&mut self) {
        let Some(morph) = self.morph.take() else {
            return;
        };
        crate::flicker_log::note(
            crate::flicker_log::Event::MorphEnd,
            [i32::from(morph.opening), 0, 0, 0, 0],
        );
        self.apply_theme();
        if morph.opening {
            if let Some(rect) = self.outline
                && let Some(dock) = &mut self.dock
            {
                dock.surface_rect(rect, true);
            }
        } else {
            self.outline = None;
            if let Some(rect) = self.dock.as_ref().map(Dock::resting_rect) {
                self.set_bounds(rect);
            }
            if let Some(dock) = &mut self.dock {
                dock.resume();
            }
        }
    }

    /// Steps the morph, and says whether it drew this frame.
    fn step_morph(&mut self) -> bool {
        let _span = util::perf::Span::new("morph");
        let Some(morph) = &self.morph else {
            return false;
        };
        util::perf::event("morph_frame");
        let timing = util::perf::hook_on("WISP_FRAME_TIMING").then(|| (Instant::now(), morph.start.elapsed()));
        if morph.opening {
            capture::type_during_morph(self);
        }
        // Typing can change the target.
        let Some(morph) = &mut self.morph else {
            return false;
        };
        let (start, at) = (morph.start, crate::frame::shown_at());
        let clock = morph.clock(at, self.animations_enabled);
        let opacity = morph.opacity();
        morph.opacity = morph.fade(at, self.animations_enabled);
        // The open launcher changing size has nothing to fade but its glass.
        let faded = morph.opacity() != opacity || self.glass_fade.is_some();
        if let Some(fade) = &self.glass_fade {
            self.palette = fade.at(at).0;
        }
        let rect = morph.place(at, self.animations_enabled);
        // Near the end the size moves less than a pixel a frame: such a frame
        // needs no resize, and once the fade is done no drawing either.
        let moved = self.outline != Some(rect);
        if moved {
            self.outline = Some(rect);
            self.place_bounds(rect, false);
        }
        let painted = moved || faded;
        if painted {
            self.paint_now();
        }
        if clock.done {
            self.finish_morph();
        }
        if let Some((tick, elapsed)) = timing {
            eprintln!(
                "morph frame timestamp_ms={:.3} work_ms={:.3} width={} height={} elapsed_ms={:.3}",
                elapsed.as_secs_f64() * 1000.0,
                tick.elapsed().as_secs_f64() * 1000.0,
                rect.right - rect.left,
                rect.bottom - rect.top,
                at.saturating_duration_since(start).as_secs_f64() * 1000.0
            );
        }
        painted
    }

    fn read_update_notice(&mut self) {
        self.updates.notify(self.hwnd);
        if self.visible {
            self.refresh_results();
        }
    }

    fn update_results(&mut self) {
        let height_before = self.window_h();
        self.selection_moved = false;
        self.scroll = 0;
        self.rows_shift = None;
        self.rebuild_results(height_before);
    }

    fn refresh_results(&mut self) {
        self.rebuild_results(self.window_h());
    }

    fn rebuild_results(&mut self, height_before: f32) {
        let _span = util::perf::Span::new("search");
        if self.surface.is_some() {
            self.clear_plugin_query();
            self.update_surface();
            if self.window_h() != height_before {
                self.apply_size();
            }
            return;
        }
        let anchor = self.selection_anchor();
        if let Some(scope) = &self.scope {
            let loading;
            let items = match (scope.drill, &self.list) {
                (Some(_), Some(list)) => list.as_slice(),
                (Some(drill), None) => {
                    loading = [commands::loading(drill)];
                    loading.as_slice()
                }
                (None, _) => scope.actions.as_slice(),
            };
            let filter = self.editor.text().trim().to_lowercase();
            self.base_results = items
                .iter()
                .filter(|item| filter.is_empty() || item.title.to_lowercase().contains(&filter))
                .cloned()
                .collect();
            self.clear_file_query();
            self.clear_plugin_query();
            self.finish_results_update(anchor.as_ref(), height_before);
            return;
        }
        keyword::normalize(&mut self.editor, &self.launcher_plugins);
        self.update_plugin_query();
        if self.keyword_mode().is_some() {
            self.base_results.clear();
            self.clear_file_query();
            self.finish_results_update(anchor.as_ref(), height_before);
            return;
        }
        let windows = commands::is_window_query(self.editor.text());
        let bang_wins = bang_beats_window_prefix(self.editor.text(), &self.config.bangs);
        self.base_results = if bang_wins {
            Vec::new()
        } else {
            let _span = util::perf::Span::new("command_results");
            commands::search(self.editor.text(), &self.command_state)
        };
        self.base_results.extend(
            keyword::suggestions(self.editor.text(), &self.launcher_plugins).map(|plugin| {
                let keyword = plugin.keyword.as_deref().unwrap_or_default();
                ResultItem::new(
                    Kind::Command,
                    plugin.name.as_str(),
                    format!("Type \"{keyword}\" and a space"),
                    Action::PluginMode(plugin.id),
                )
                .glyph(commands::glyph::PLUGIN)
                .verb("Open")
            }),
        );
        self.base_results.extend(commands::open_windows::target_items(
            self.editor.text(),
            self.previous_target.as_ref(),
        ));
        if !windows || bang_wins {
            // A bang that wins over "w " searches without the prefix.
            let text = self.editor.text();
            let query = if bang_wins {
                commands::without_window_prefix(text)
            } else {
                text
            };
            self.base_results.extend(self.surfaces.search(query));
            let _span = util::perf::Span::new("search_results");
            self.base_results
                .extend(self.searcher.search(query, &self.apps, &self.history, &self.config));
        }
        if !crate::channel::NIGHTLY
            && self.config.check_for_updates
            && self.editor.text().is_empty()
            && self.updates.state.available()
        {
            let version = &self.updates.state.version;
            self.base_results.insert(
                0,
                ResultItem::new(
                    Kind::Command,
                    format!("Update Wisp to {version}"),
                    "Open Settings to update",
                    Action::Update,
                )
                .glyph("\u{E777}")
                .verb("Update"),
            );
            self.base_results.insert(
                1,
                ResultItem::new(
                    Kind::Command,
                    format!("What's new in Wisp {version}"),
                    "Open the release notes",
                    Action::Open(release_notes(version)),
                )
                .glyph("\u{E946}")
                .verb("Open"),
            );
        }
        if let Some(armed) = &self.armed {
            for item in &mut self.base_results {
                if let Action::Command(command @ Command::Power(power)) = &item.action
                    && command == armed
                {
                    item.title = format!("Press Enter again to {}", power.title().to_lowercase());
                    item.subtitle = "Type anything to cancel".into();
                }
            }
        }

        let scope = if self.config.file_search && !windows {
            FileScope::of(self.editor.text(), &self.base_results, &self.config.bangs)
        } else {
            FileScope::None
        };
        let (file_query, limit) = match scope {
            FileScope::None => (None, 0),
            FileScope::Mixed(query) => (Some(query), MIXED_FILE_RESULTS),
            FileScope::Only(query) => (Some(query), ONLY_FILE_RESULTS),
        };
        match file_query {
            None => self.clear_file_query(),
            Some(query)
                if !self
                    .file_query
                    .as_ref()
                    .is_some_and(|active| active.matches(query, limit)) =>
            {
                let exclude = Arc::from(self.config.file_search_exclude.as_slice());
                let id = self
                    .file_search
                    .search(query, limit, exclude, self.config.file_search_everything);
                // Keep the previous file rows until the new ones arrive, so the
                // rows below the apps don't flicker and the launcher keeps its
                // height on each keystroke. The id drops replies to older queries.
                self.file_query = Some(FileQuery {
                    id,
                    text: query.into(),
                    limit,
                });
            }
            Some(_) => {}
        }

        if crate::dock::mock::on() && !self.editor.text().trim().is_empty() {
            self.plugin_rows = crate::dock::mock::launcher()
                .into_iter()
                .map(|item| PluginRow { item, early: true })
                .collect();
        }

        self.finish_results_update(anchor.as_ref(), height_before);
    }

    fn clear_file_query(&mut self) {
        if self.file_query.take().is_some() {
            self.file_search.cancel();
        }
        self.file_results.clear();
    }

    fn selection_anchor(&self) -> Option<ResultItem> {
        if self.selection_moved {
            self.results.get(self.selected).cloned()
        } else {
            None
        }
    }

    fn finish_results_update(&mut self, anchor: Option<&ResultItem>, height_before: f32) {
        self.merge_results();
        let selected = result_selection(&self.results, anchor, self.selected);
        self.set_selection(selected);
        self.fit_selection();
        if self.window_h() != height_before {
            self.apply_size();
        }
        self.invalidate();
    }

    /// Rebuilds `results` from `base_results`, `file_results` and plugin rows.
    fn merge_results(&mut self) {
        let _span = util::perf::Span::new("merge_results");
        if let Some(mode) = self.keyword_mode() {
            let waiting = mode.first_batch.waiting();
            self.results.clear();
            self.results.extend(self.plugin_rows.iter().map(|row| row.item.clone()));
            if waiting {
                self.results
                    .push(ResultItem::new(Kind::Plugin, "Waiting for results…", "", Action::None));
            }
            capture::limit_rows(&mut self.results);
            return;
        }
        {
            let base = &self.base_results;
            let web = base.iter().position(|r| r.kind == Kind::Web).unwrap_or(base.len());
            let (before, after) = base.split_at(web);
            self.results.clear();
            let files = self.file_results.iter().filter(|file| !duplicates_app(file, base));
            self.results.extend(before.iter().cloned());
            self.results.extend(files.cloned());
            self.results.extend(after.iter().cloned());
            if self.scope.is_none() {
                group_by_section(&mut self.results);
            }
        }
        if !self.plugin_rows.is_empty() {
            // Plugin rows stay out of the grouping: an early row joins the
            // built-in matches and a late one stays at the bottom.
            let early: Vec<_> = self
                .plugin_rows
                .iter()
                .filter(|row| row.early)
                .map(|row| row.item.clone())
                .collect();
            let late: Vec<_> = self
                .plugin_rows
                .iter()
                .filter(|row| !row.early)
                .map(|row| row.item.clone())
                .collect();
            merge_plugin_rows(&mut self.results, early, late);
        }
        capture::limit_rows(&mut self.results);
    }

    /// File icons are cached per program or shortcut, so a long session of
    /// searches keeps adding them. Past a limit, drop them while hidden; the
    /// next search loads the ones it shows again.
    fn trim_file_icons(&mut self) {
        const MAX_PER_FILE_ICONS: usize = 512;
        if self.icons.keys().filter(|key| files::is_per_file_icon(key)).count() <= MAX_PER_FILE_ICONS {
            return;
        }
        self.icons.retain(|key, _| !files::is_per_file_icon(key));
        self.renderer.clear_icons();
        self.file_search.forget_file_icons();
        // Search again on the next open, so the shown files get their icons back.
        self.clear_file_query();
    }

    fn drain_file_results(&mut self) {
        let (mut latest, mut new_icons) = (None, false);
        while let Ok(results) = self.file_events.try_recv() {
            // Icons are cached even for results that are already outdated.
            new_icons |= !results.icons.is_empty();
            self.icons.extend(results.icons);
            if let Some(hits) = results.hits
                && self.file_query.as_ref().is_some_and(|query| query.accepts(results.id))
            {
                latest = Some(hits);
            }
        }
        let Some(hits) = latest.filter(|hits| !hits.is_empty() || !self.file_results.is_empty()) else {
            if new_icons {
                self.invalidate();
            }
            return;
        };

        let height_before = self.window_h();
        let anchor = self.selection_anchor();
        self.file_results = hits.into_iter().map(search::file_result).collect();
        self.finish_results_update(anchor.as_ref(), height_before);
    }

    /// The bytes of `keyword ` shown as the chip while a plugin is addressed.
    /// The editor keeps them, but the caret never enters them, so Backspace
    /// at the start of the shown text removes the chip.
    /// Starts a plugin's keyword mode, as if its keyword
    /// and a space had been typed.
    fn type_keyword(&mut self, id: crate::plugins::Id) {
        self.sync_launcher_plugins();
        let Some(keyword) = self
            .launcher_plugins
            .iter()
            .find(|plugin| plugin.id == id)
            .and_then(|plugin| plugin.keyword.clone())
        else {
            return;
        };
        self.editor.set_text(&format!("{keyword} "));
        self.editor.keep_after(self.keyword_prefix());
        self.armed = None;
        self.leave_preview(true);
        self.update_results();
        self.restart_caret();
    }

    fn keyword_prefix(&self) -> usize {
        if self.scope.is_some() || self.surface.is_some() {
            return 0;
        }
        let text = self.editor.text();
        match keyword::find(text, &self.launcher_plugins) {
            Some((_, keyword::Query::Scoped(suffix))) => text.len() - suffix.len(),
            _ => 0,
        }
    }

    fn keyword_mode(&self) -> Option<&KeywordMode> {
        self.plugin_query.as_ref()?.keyword.as_ref()
    }

    fn waiting_keyword_query(&self) -> Option<wisp_plugin_api::Number> {
        let query = self.plugin_query.as_ref()?;
        query.keyword.as_ref()?.first_batch.waiting().then_some(query.id)
    }

    /// Starts or supersedes the plugin launcher query when the text or providers change.
    fn update_plugin_query(&mut self) {
        if self.launcher_plugins.is_empty() {
            if self.plugin_query.is_some() {
                self.clear_plugin_query();
            }
            return;
        }
        let text = self.editor.text();
        if self.plugin_query.as_ref().is_some_and(|current| current.text == text) {
            return;
        }
        let text = text.to_owned();
        let matched = keyword::find(&text, &self.launcher_plugins);
        let mode = matched.and_then(|(provider, matched)| match matched {
            keyword::Query::Bare => None,
            keyword::Query::Scoped(_) => Some(KeywordMode {
                plugin: provider.id,
                first_batch: keyword::FirstBatch::default(),
            }),
        });
        let asks_global = mode.is_none() && !text.trim().is_empty() && self.launcher_plugins.iter().any(|p| p.global);
        let keyword_ask = matched.map(|(provider, matched)| {
            (
                provider.id,
                wisp_plugin_api::QueryText::new(matched.text()).expect("bounded editor text"),
            )
        });
        self.clear_plugin_query();
        self.plugin_next_id = self.plugin_next_id.wrapping_add(1).max(1);
        let Some(id) = wisp_plugin_api::Number::new(self.plugin_next_id) else {
            return;
        };
        self.plugin_query = Some(PluginQuery {
            id,
            text,
            started: Instant::now(),
            keyword: mode,
            asked: std::collections::BTreeSet::new(),
            done: std::collections::BTreeSet::new(),
            epochs: std::collections::BTreeMap::new(),
        });
        if let Some((plugin, text)) = keyword_ask {
            self.ask_plugin(plugin, id, text);
        }
        if asks_global {
            self.plugin_global = Some(id);
            unsafe {
                SetTimer(Some(self.hwnd), PLUGIN_QUERY_TIMER, PLUGIN_STABLE_MS, None);
            }
        }
    }

    /// Takes the dock's launcher providers, which change with the config and
    /// with installed packages (an update can change a keyword).
    fn sync_launcher_plugins(&mut self) {
        let launcher_plugins = self
            .dock
            .as_ref()
            .map(|dock| dock.launcher_plugins().to_vec())
            .unwrap_or_default();
        if self.launcher_plugins != launcher_plugins {
            self.launcher_plugins = launcher_plugins;
            // A new provider list needs a fresh query, even for the same text.
            self.clear_plugin_query();
            if self.visible {
                self.refresh_results();
            }
        }
    }

    /// The query stopped changing: ask the global plugins.
    fn plugin_query_stable(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PLUGIN_QUERY_TIMER);
        }
        let Some(id) = self.plugin_global.take() else {
            return;
        };
        let Some(query) = self.plugin_query.as_ref().filter(|query| query.id == id) else {
            return;
        };
        let Some(text) = plugin_text(&query.text) else {
            return;
        };
        let globals: Vec<_> = self
            .launcher_plugins
            .iter()
            .filter(|provider| provider.global)
            .map(|provider| provider.id)
            .collect();
        for plugin in globals {
            self.ask_plugin(plugin, id, text.clone());
        }
    }

    fn ask_plugin(
        &mut self,
        plugin: crate::plugins::Id,
        id: wisp_plugin_api::Number,
        text: wisp_plugin_api::QueryText,
    ) {
        let newly_asked = self
            .plugin_query
            .as_mut()
            .is_some_and(|query| query.asked.insert(plugin));
        if newly_asked && let Some(dock) = &mut self.dock {
            dock.query_launcher(plugin, id, text);
        }
    }

    fn clear_plugin_query(&mut self) {
        self.plugin_query = None;
        self.plugin_rows.clear();
        self.plugin_global = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PLUGIN_QUERY_TIMER);
            let _ = KillTimer(Some(self.hwnd), PLUGIN_OPEN_TIMER);
        }
    }

    fn expire_plugin_open(&mut self) {
        if let Some(mode) = self.plugin_query.as_mut().and_then(|query| query.keyword.as_mut())
            && !mode.first_batch.expire(Instant::now())
        {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PLUGIN_OPEN_TIMER);
        }
    }

    /// Takes rows the plugin host has for the current query. Older IDs drop.
    fn drain_plugin_launcher(&mut self) {
        let updates = self.dock.as_mut().map(Dock::take_launcher_results).unwrap_or_default();
        // A surface replaced the results; its search is not the plugin's.
        if updates.is_empty() || self.surface.is_some() {
            return;
        }
        let Some(query) = &self.plugin_query else {
            return;
        };
        let id = query.id;
        let now = Instant::now();
        let early = plugin_early(query.started, now);
        let mut changed = false;
        let mut open_first = false;
        for (plugin, update) in updates {
            // Rows from an older keystroke are stale.
            let query = self.plugin_query.as_mut().expect("current query");
            if update.id != id || !query.asked.contains(&plugin) {
                continue;
            }
            // A restarted companion answers the replayed query from scratch,
            // so its rows replace the ones its predecessor sent.
            if query
                .epochs
                .insert(plugin, update.epoch)
                .is_some_and(|old| old != update.epoch)
            {
                query.done.remove(&plugin);
                self.plugin_rows
                    .retain(|row| !matches!(row.item.action, Action::Plugin { plugin: from, .. } if from == plugin));
                changed = true;
            }
            if query.done.contains(&plugin) {
                continue;
            }
            if let Some(mode) = &mut query.keyword
                && mode.plugin == plugin
                && mode.first_batch.waiting()
            {
                open_first = mode.first_batch.receive(update.first_has_items, now);
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), PLUGIN_OPEN_TIMER);
                }
            }
            if update.done {
                query.done.insert(plugin);
            }
            for item in update.items {
                let item = self.plugin_result(plugin, id, item);
                self.plugin_rows.push(PluginRow { item, early });
            }
            changed = true;
        }
        if changed {
            let height_before = self.window_h();
            let anchor = self.selection_anchor();
            self.finish_results_update(anchor.as_ref(), height_before);
        }
        if open_first && let Some(result) = self.results.first().cloned() {
            self.perform(&result.action, &result.title, result.kind, false);
        }
    }

    fn plugin_result(
        &mut self,
        plugin: crate::plugins::Id,
        query: wisp_plugin_api::Number,
        item: wisp_plugin_api::LauncherItem,
    ) -> ResultItem {
        let subtitle = if self.keyword_mode().is_some() {
            item.subtitle.as_ref().map_or("", |text| text.as_str()).to_owned()
        } else {
            let name = self
                .launcher_plugins
                .iter()
                .find(|provider| provider.id == plugin)
                .map_or(plugin.as_str(), |provider| provider.name.as_str());
            match &item.subtitle {
                Some(subtitle) => format!("{name} \u{00B7} {}", subtitle.as_str()),
                None => name.to_owned(),
            }
        };
        let action = Action::Plugin {
            plugin,
            query,
            action: item.action,
            after: crate::search::PluginAfter::Close,
        };
        let mut result = ResultItem::new(Kind::Plugin, item.title.as_str(), subtitle, action);
        if let Some(icon) = &item.icon {
            (result.icon, result.glyph) = self.plugin_icon(plugin, icon);
        }
        let icons: Vec<_> = item
            .more
            .iter()
            .map(|more| {
                use crate::commands::glyph;
                use wisp_plugin_api::ActionIcon;
                match more.icon {
                    ActionIcon::Row => (result.icon.clone(), result.glyph),
                    ActionIcon::Copy => (None, Some(glyph::COPY)),
                    ActionIcon::Edit => (None, Some(glyph::EDIT)),
                    ActionIcon::Delete => (None, Some(glyph::DELETE)),
                    ActionIcon::Custom(id) => (self.registered_plugin_icon(plugin, id, false), None),
                }
            })
            .collect();
        result.more = item
            .more
            .iter()
            .zip(icons)
            .map(|(more, icon)| {
                use wisp_plugin_api::Then;
                let after = match more.then {
                    Then::Close => crate::search::PluginAfter::Close,
                    Then::Stay => crate::search::PluginAfter::Stay,
                    Then::Fill => {
                        crate::search::PluginAfter::Fill(item.fill.as_ref().map_or("", |fill| fill.as_str()).to_owned())
                    }
                };
                let action = Action::Plugin {
                    plugin,
                    query,
                    action: more.action,
                    after,
                };
                let mut row = ResultItem::new(Kind::Plugin, more.label.as_str(), item.title.as_str(), action);
                (row.icon, row.glyph) = icon;
                row
            })
            .collect();
        result
    }

    /// A row's icon key and fallback glyph. Registered icons are decoded once.
    fn plugin_icon(
        &mut self,
        plugin: crate::plugins::Id,
        icon: &wisp_plugin_api::Icon,
    ) -> (Option<String>, Option<&'static str>) {
        use wisp_plugin_api::Icon;
        match icon {
            Icon::App(app) => (Some(app.as_str().to_owned()), None),
            Icon::Custom(id) | Icon::CustomAccent(id) => (
                self.registered_plugin_icon(plugin, *id, matches!(icon, Icon::CustomAccent(_))),
                None,
            ),
            Icon::Music => (None, Some("\u{E8D6}")),
            Icon::Play => (None, Some(crate::commands::glyph::PLAY)),
            Icon::Pause => (None, Some(crate::commands::glyph::PAUSE)),
            Icon::Previous => (None, Some(crate::commands::glyph::PREVIOUS)),
            Icon::Next => (None, Some(crate::commands::glyph::NEXT)),
            Icon::Timer => (None, Some(crate::commands::glyph::CLOCK)),
            Icon::Label(_) => (None, Some("\u{E8BD}")),
            Icon::Game | Icon::Note => (None, Some(crate::plugins::icon_glyph(icon))),
        }
    }

    fn registered_plugin_icon(&mut self, plugin: crate::plugins::Id, id: u16, accent: bool) -> Option<String> {
        let key = format!("plugin:{}:{id}", plugin.as_str());
        if self.icons.contains_key(&key) {
            return Some(key);
        }
        let bitmap = self.dock.as_ref()?.plugin_icon(plugin, id)?;
        let color = if accent { self.palette.accent } else { self.palette.icon };
        let tint = [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as u8);
        let pixels = crate::indexer::IconPixels {
            width: bitmap.side,
            height: bitmap.side,
            bgra: bitmap.bgra(tint).into_owned(),
        };
        self.icons.insert(key.clone(), Arc::new(pixels));
        Some(key)
    }

    fn move_selection(&mut self, delta: isize, wrap: bool) {
        let len = self.results.len() as isize;
        if len == 0 {
            self.set_selection(0);
            return;
        }
        let old = (self.selected, self.scroll);
        let glides = (self.highlight, self.rows_shift);
        let sections = self.visible_sections();
        let old_height = self.window_h();
        let target = self.selected as isize + delta;
        let selected = if wrap {
            target.rem_euclid(len)
        } else {
            target.clamp(0, len - 1)
        } as usize;
        self.selection_moved = true;
        self.set_selection(selected);
        self.fit_selection();
        if self.scroll != old.1 && self.window_h() != old_height {
            self.apply_size();
        }
        // At either end of the list the wheel has nothing left to move.
        if (self.selected, self.scroll) != old {
            self.glide_to_selection(old, &sections, glides);
            self.invalidate();
        }
    }

    /// Moves the highlight to the selected row from the one next to it, and
    /// the rows to their places where that scrolled the list by one. Both
    /// jump across a longer way. The rest is as it was before the move.
    fn glide_to_selection(
        &mut self,
        (selected, scroll): (usize, usize),
        sections: &[u8],
        (highlight, rows_shift): (Option<crate::motion::Tween>, Option<crate::motion::Tween>),
    ) {
        if !self.animations_enabled
            || selected.abs_diff(self.selected) != 1
            || scroll.abs_diff(self.scroll) > 1
            || !(scroll..scroll + sections.len()).contains(&selected)
        {
            return;
        }
        let bottom = self.bottom();
        let now_sections = self.visible_sections();
        let before = |index: usize| layout::row_top(index - scroll, sections, 0.0, bottom);
        let after = |index: usize| layout::row_top(index - self.scroll, &now_sections, 0.0, bottom);
        let now = Instant::now();
        let glide = |rest: Option<crate::motion::Tween>, by: f32| {
            // No further than one step, which is all there is to show for it.
            let most = by.abs().max(layout::ROW_H);
            let from = (rest.map_or(0.0, |glide| glide.value(now)) + by).clamp(-most, most);
            (from != 0.0).then(|| {
                let (length, curve) = (crate::motion::QUICK, crate::motion::Curve::Enter);
                crate::motion::Tween::new(now, from, 0.0, length, curve)
            })
        };
        // The highlight is where it was on screen, whichever row was there.
        let highlight = glide(highlight, before(selected) - after(self.selected));
        // A list scrolled by one goes on by the row that both views show.
        let shift = if scroll == self.scroll {
            0.0
        } else if (self.scroll..self.scroll + now_sections.len()).contains(&selected) {
            before(selected) - after(selected)
        } else {
            return;
        };
        self.highlight = highlight;
        self.rows_shift = glide(rows_shift, shift);
        request_frames();
    }

    fn fit_selection(&mut self) {
        self.scroll = self.scroll.min(self.selected);
        // Headers take room too, so how many rows fit depends on the scroll.
        while self.scroll < self.selected && self.selected >= self.scroll + self.visible_rows() {
            self.scroll += 1;
        }
    }

    fn set_selection(&mut self, selected: usize) {
        if selected != self.selected {
            self.highlight = None;
            self.rows_shift = None;
        }
        self.selected = selected;
        let Some(session) = &self.preview else {
            return;
        };
        let path = self.selected_preview_path().map(str::to_owned);
        if path == session.selection {
            return;
        }
        if let Some(shape) = self.preview_shape.as_mut().filter(|shape| shape.window.is_none()) {
            // qlite drops a switch that comes before its preview.
            shape.held = true;
        } else if let Some(path) = &path {
            let host = self.preview_host.as_ref().filter(|_| self.preview_shape.is_some());
            preview::Message::Switch.send(path, host.and_then(preview::host::Host::spec));
        }
        self.preview = Some(PreviewSession { selection: path });
    }

    fn activate(&mut self, admin: bool) {
        if let Some(mode) = self.plugin_query.as_mut().and_then(|query| query.keyword.as_mut())
            && mode.first_batch.waiting()
        {
            if mode.first_batch.request_open(Instant::now()) {
                unsafe {
                    SetTimer(Some(self.hwnd), PLUGIN_OPEN_TIMER, keyword::OPEN_WAIT_MS, None);
                }
            }
            return;
        }
        let Some(result) = self.results.get(self.selected).cloned() else {
            return;
        };
        self.perform(&result.action, &result.title, result.kind, admin);
    }

    fn perform(&mut self, action: &Action, title: &str, kind: Kind, admin: bool) {
        let outcome = match action {
            Action::Launch {
                id,
                path,
                admin: as_admin,
            } => {
                let result = launch::app(id, path.as_deref(), admin || *as_admin);
                if result.is_ok() {
                    self.history.record(id);
                    self.update_dock_apps();
                }
                result
            }
            Action::DockPin { id, name, path, pinned } => {
                let file = util::data_dir().join("dock-pins.toml");
                let mut pins = crate::dock::pins::load(&file);
                crate::dock::pins::set(
                    &mut pins,
                    crate::dock::pins::Pin {
                        id: id.clone(),
                        name: name.clone(),
                        path: path.clone(),
                    },
                    *pinned,
                );
                if let Err(error) = crate::dock::pins::save(&file, &pins) {
                    tray::notify(self.hwnd, "Could not save dock pins", &error.to_string(), true);
                    return;
                }
                if let Some(dock) = &mut self.dock {
                    dock.reload_pins();
                }
                self.leave_scope();
                return;
            }
            Action::SoundView => {
                if let Some(index) = self.surface_named("Sound") {
                    self.open_surface(index);
                }
                return;
            }
            Action::SurfaceBack => {
                self.leave_surface();
                return;
            }
            Action::Update => launch::update_settings(),
            Action::Copy(text) => system::set_clipboard(self.hwnd, text),
            Action::Open(target) => launch::open(target),
            Action::Shell { command, .. } if command.is_empty() => return,
            Action::Shell {
                command,
                admin: as_admin,
            } => launch::shell(command, admin || *as_admin),
            Action::Reveal(path) => launch::reveal(path),
            Action::None => return,
            Action::Command(command) => {
                self.run_command(command.clone());
                return;
            }
            Action::Surface(index) => {
                self.open_surface(*index);
                return;
            }
            Action::PluginMode(plugin) => {
                self.type_keyword(*plugin);
                return;
            }
            Action::Plugin {
                plugin,
                query,
                action,
                after,
            } => {
                if let Some(dock) = &mut self.dock {
                    dock.open_launcher_result(*plugin, *query, *action);
                }
                match after.clone() {
                    crate::search::PluginAfter::Close => self.hide_after_launch(),
                    crate::search::PluginAfter::Stay => {
                        // The open goes out before the fresh query, so the
                        // new rows show what it changed.
                        self.leave_scope();
                        self.clear_plugin_query();
                        self.refresh_results();
                    }
                    crate::search::PluginAfter::Fill(text) => {
                        self.leave_scope();
                        let head = self.editor.text()[..self.keyword_prefix()].to_owned();
                        self.editor.set_text(&format!("{head}{text}"));
                        self.editor.keep_after(self.keyword_prefix());
                        self.armed = None;
                        self.update_results();
                        self.restart_caret();
                    }
                }
                return;
            }
        };
        match outcome {
            Ok(()) => self.hide_after_launch(),
            Err(e) if launch::is_cancelled(&e) => {}
            Err(e) => tray::notify(
                self.hwnd,
                &format!("Could not {} {}", kind.verb().to_lowercase(), title),
                &e.message(),
                true,
            ),
        }
    }

    /// Hides after a result opened. With `clear_search`, also discards the
    /// search, including the query behind an open list.
    fn hide_after_launch(&mut self) {
        self.hide();
        if !self.config.clear_search {
            return;
        }
        self.editor.clear();
        self.clear_file_query();
        if let Some(scope) = &mut self.scope {
            scope.query.clear();
        }
        if let Some(open) = &mut self.surface {
            open.query.clear();
        }
    }

    /// Toggles and adjustments stay open and show the new state. Other
    /// commands close the launcher. Commands that lose work need a second Enter.
    fn run_command(&mut self, command: Command) {
        match &command {
            Command::PluginTile { plugin, tile, action } => {
                let tile = wisp_plugin_api::TileIndex::new(*tile);
                if let (Some(dock), Some(tile)) = (&self.dock, tile) {
                    dock.plugin_tile_activate(*plugin, tile, *action);
                }
                self.update_surface();
                return;
            }
            Command::RadioView(wifi) => {
                if let Some(index) = self.surface_named(if *wifi { "Wi-Fi" } else { "Bluetooth" }) {
                    self.open_surface(index);
                }
                return;
            }
            Command::RadioSelect(id) => {
                self.select_radio(id);
                return;
            }
            Command::WifiPower(on) | Command::BluetoothPower(on) if self.radios.wifi.is_some() => {
                self.radios.request_power(*on, self.hwnd, WM_APP_COMMANDS);
                self.update_surface();
                return;
            }
            _ => {}
        }

        if let Command::Power(power) = command
            && power.needs_confirmation()
            && self.armed.as_ref() != Some(&command)
        {
            self.armed = Some(command);
            self.refresh_results();
            return;
        }
        self.armed = None;
        match command {
            Command::Quit => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_APP_QUIT, WPARAM(0), LPARAM(0));
                return;
            },
            Command::WispSettings => {
                if let Err(error) = launch::settings(false) {
                    tray::notify(self.hwnd, "Could not open Settings", &error.message(), true);
                } else {
                    // Keep foreground rights until the deferred Settings message runs.
                    self.previous_foreground = HWND::default();
                }
                self.hide_after_launch();
                return;
            }
            // These need the launcher's foreground rights, so they run here.
            Command::FocusWindow(hwnd) => {
                if let Err(error) = commands::open_windows::focus(hwnd) {
                    tray::notify(self.hwnd, "Wisp", &error, true);
                }
                self.hide_after_launch();
                return;
            }
            Command::WindowControl(ref target, control) => {
                if !target.valid() {
                    tray::notify(self.hwnd, "Wisp", "The original window was closed or replaced.", true);
                    return;
                }
                self.hide();
                if let Err(error) = target.run(control) {
                    tray::notify(self.hwnd, "Wisp", &error, true);
                }
                return;
            }
            Command::Power(power) => {
                self.hide();
                if let Err(error) = commands::power::run(power) {
                    tray::notify(self.hwnd, "Wisp", &error, true);
                }
                return;
            }
            _ => {}
        }
        // Show the new state now; the worker confirms it.
        surface::apply(&command, &mut self.command_state);
        match &command {
            Command::NightLight(on) => self.command_state.night_light = Some(*on),
            Command::LightMode(light) => self.command_state.color_modes = Some([*light; 2]),
            Command::WifiPower(on) => {
                if let Some(Some(wifi)) = &mut self.command_state.wifi {
                    wifi.on = *on;
                    wifi.network = wifi.network.take().filter(|_| *on);
                }
            }
            Command::BluetoothPower(on) => {
                if let Some(Some(bluetooth)) = &mut self.command_state.bluetooth {
                    bluetooth.on = *on;
                    bluetooth.connected.retain(|_| *on);
                }
            }
            Command::Volume(percent) => {
                if let Some(Some(audio)) = &mut self.command_state.audio {
                    audio.volume = *percent;
                    audio.muted = *percent == 0;
                }
            }
            Command::Mute(muted) => {
                if let Some(Some(audio)) = &mut self.command_state.audio {
                    audio.muted = *muted;
                }
            }
            Command::Brightness(percent) => {
                if let Some(Some(level)) = &mut self.command_state.brightness {
                    *level = *percent;
                }
            }
            Command::CloseWindow(hwnd) => self.command_state.windows.retain(|w| w.hwnd != *hwnd),
            _ => {}
        }
        let stays_open = command.stays_open();
        self.commands.run(command);
        self.commands_sent += 1;
        if !stays_open {
            self.hide();
            return;
        }
        // Reload an open list, since the command may change it.
        if let Some(drill) = self.scope.as_ref().and_then(|s| s.drill) {
            self.list = None;
            self.commands.list(drill);
        }
        self.refresh_results();
    }

    /// Opens the selected result's list: a command's items or the result's actions.
    pub(super) fn enter_scope(&mut self) {
        if self.scope.is_some() {
            return;
        }
        let Some(item) = self.results.get(self.selected) else {
            return;
        };
        if !item.has_more() {
            return;
        }
        if let Action::Surface(index) = item.action {
            self.open_surface(index);
            return;
        }
        let (title, drill, actions) = match item.drill {
            Some(drill) => {
                self.list = None;
                self.commands.list(drill);
                (drill.title().to_string(), Some(drill), Vec::new())
            }
            None => {
                let mut actions = item.actions();
                let pins = crate::dock::pins::load(&util::data_dir().join("dock-pins.toml"));
                let pinned = item
                    .dock_pin_target()
                    .is_some_and(|(id, path)| pins.iter().any(|pin| pin.matches(id, path)));
                if let Some(action) = item.dock_action(pinned) {
                    actions.push(action);
                }
                if actions.is_empty() {
                    return;
                }
                (item.title.clone(), None, actions)
            }
        };
        self.scope = Some(Scope {
            title,
            drill,
            actions,
            query: self.editor.text().to_string(),
        });
        self.editor.set_text("");
        self.update_results();
    }

    /// Returns to the results the list was opened from. Returns false if no list is open.
    fn leave_scope(&mut self) -> bool {
        let Some(scope) = self.scope.take() else {
            return false;
        };
        self.list = None;
        self.editor.set_text(&scope.query);
        self.update_results();
        true
    }

    fn accepts_slider(&self, slot: Slot) -> bool {
        let drag = self.slider_drag.as_ref();
        self.surface.as_ref().is_some_and(|open| {
            let dragging =
                drag.is_some_and(|(id, _)| open.widgets.iter().any(|w| w.id == *id && w.quick == Some(slot)));
            open.live.is_some() && outside_updates(self.commands_ran, self.commands_sent, dragging)
        })
    }

    fn drain_command_events(&mut self) {
        let mut changed = self.radios.wifi.is_some();
        let mut icons_changed = false;
        self.radios.take();
        while let Ok(event) = self.command_events.try_recv() {
            match event {
                commands::Event::State(mut state, ran) => {
                    self.commands_ran = ran;
                    // The worker read this before running every command sent,
                    // so keep what the launcher shows for those.
                    if ran < self.commands_sent {
                        let shown = &self.command_state;
                        state.night_light = shown.night_light;
                        state.power_saver = shown.power_saver;
                        state.color_modes = shown.color_modes;
                        state.wifi = shown.wifi.clone();
                        state.bluetooth = shown.bluetooth.clone();
                        state.audio = shown.audio.clone();
                        state.brightness = shown.brightness;
                        // Keep the shown play state, but take a new track's details.
                        if let (Some(Some(media)), Some(Some(old))) = (&mut state.media, &shown.media) {
                            media.playing = old.playing;
                        }
                        state.outputs = shown.outputs.clone();
                        state.windows = shown.windows.clone();
                        for session in &mut state.sessions {
                            if let Some(old) = shown.sessions.iter().find(|s| s.pid == session.pid) {
                                session.volume = old.volume;
                                session.muted = old.muted;
                            }
                        }
                    } else if self.surface.as_ref().is_some_and(|open| open.live.is_some()) {
                        if self.accepts_slider(Slot::Volume) {
                            commands::audio::update_level(&mut state.audio);
                        } else {
                            state.audio = self.command_state.audio.clone();
                        }
                        state.brightness = if self.accepts_slider(Slot::Brightness) {
                            commands::brightness::shown().or(state.brightness)
                        } else {
                            self.command_state.brightness
                        };
                    }
                    changed |= self.command_state != *state;
                    let saver_changed = self.command_state.power_saver != state.power_saver;
                    let art = |state: &commands::State| state.media.as_ref().and_then(|m| m.as_ref()?.art.clone());
                    if let Some(old) = art(&self.command_state)
                        && art(&state).as_ref() != Some(&old)
                    {
                        self.icons.remove(&old);
                        self.renderer.forget_icon(&old);
                    }
                    self.command_state = *state;
                    if saver_changed {
                        self.apply_theme();
                    }
                }
                commands::Event::SearchCatalog => changed = true,
                commands::Event::Icons(icons) => {
                    icons_changed |= !icons.is_empty();
                    self.icons.extend(icons);
                }
                commands::Event::List(drill, items) => {
                    if self.scope.as_ref().is_some_and(|s| s.drill == Some(drill)) {
                        self.list = Some(items);
                        changed = true;
                    }
                }
                commands::Event::Failed(error) => tray::notify(self.hwnd, "Wisp", &error, true),
            }
        }
        if changed && self.visible {
            self.refresh_results();
        } else if icons_changed {
            self.invalidate();
        }
    }

    fn reveal_selected(&mut self) {
        if let Some(path) = self.results.get(self.selected).and_then(ResultItem::path)
            && launch::reveal(path).is_ok()
        {
            self.hide_after_launch();
        }
    }

    fn copy_selected_path(&mut self) {
        if let Some(path) = self.results.get(self.selected).and_then(ResultItem::path) {
            let _ = system::set_clipboard(self.hwnd, path);
        }
    }

    fn selected_preview_path(&self) -> Option<&str> {
        self.results
            .get(self.selected)
            .filter(|item| self.surface.is_none() && matches!(item.kind, Kind::File | Kind::Folder))
            .and_then(ResultItem::path)
    }

    fn toggle_preview(&mut self) {
        // The launcher is the preview's frame: closing it is Wisp's to do.
        if self.preview_shape.is_some() {
            self.leave_preview(true);
            return;
        }
        let Some(path) = self.selected_preview_path().map(str::to_owned) else {
            return;
        };
        if self.preview.is_none() {
            self.set_topmost(false);
        }
        let frame = self.preview_frame();
        let colours = preview::host::Colours::of(&self.palette);
        let hwnd = self.hwnd;
        let host = self.preview_host.get_or_insert_with(|| preview::host::Host::new(hwnd));
        preview::Message::Toggle.send(&path, frame.and_then(|frame| host.toggle(frame, colours)));
        self.preview = Some(PreviewSession { selection: Some(path) });
    }

    /// Where a preview in Wisp's frame goes: around the launcher at its
    /// tallest, on the launcher's monitor.
    fn preview_frame(&self) -> Option<RECT> {
        let mut launcher = self.launcher_rect();
        let tallest = self.px(layout::height(self.list_rows()));
        if self.bottom() {
            launcher.top = launcher.top.min(launcher.bottom - tallest);
        } else {
            launcher.bottom = launcher.bottom.max(launcher.top + tallest);
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let monitor = MonitorFromRect(&launcher, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(monitor, &mut info).ok().ok()?;
        }
        Some(preview::host::frame(launcher, info.rcWork, self.dpi as f32 / 96.0))
    }

    /// News of the preview in Wisp's frame, from qlite or the preview worker.
    fn on_preview(&mut self, what: usize) {
        let Some(host) = &mut self.preview_host else {
            return;
        };
        match what {
            // A test of the wait for a preview that never says it is ready.
            preview::host::READY if util::perf::hook_on("WISP_PREVIEW_DEAF") => {}
            preview::host::STARTED => {
                if let Some(frame) = host.started() {
                    self.enter_preview(frame);
                }
            }
            // Closed from qlite: the launcher is as it was before.
            preview::host::CLOSED => {
                if host.closed() {
                    // Closed with the focus in it: the launcher has it back.
                    if self.preview_focused {
                        self.take_focus();
                    }
                    self.leave_preview(false);
                }
            }
            _ => self.land_preview(what == preview::host::READY),
        }
    }

    /// qlite is opening the preview, out of sight: the launcher's window
    /// starts growing into its frame.
    fn enter_preview(&mut self, frame: RECT) {
        // A launcher still opening stops where it is.
        self.finish_morph();
        let from = self.outline.unwrap_or_else(|| self.current_rect());
        let fill = preview::host::Colours::of(&self.palette).fill();
        self.preview_shape = Some(preview::host::Shape::new(frame, fill, from));
        unsafe {
            SetTimer(Some(self.hwnd), PREVIEW_TIMER, PREVIEW_READY_MS, None);
        }
        self.step_preview();
        request_frames();
    }

    /// qlite has shown the preview, or had its time to. Wisp brings it into
    /// the frame, too faint to see, and mirrors it in the launcher's window.
    fn land_preview(&mut self, signalled: bool) {
        let Some(host) = &mut self.preview_host else {
            return;
        };
        if host.unseen() {
            // Closed before it showed: it showed out of sight, so close it there.
            if let Some(window) = host.window() {
                window.close();
            }
            return;
        }
        let Some(shape) = &mut self.preview_shape else {
            return;
        };
        // A preview following the selection signals each file it shows.
        if shape.window.is_some() || shape.stage == preview::host::Stage::Leaving {
            return;
        }
        shape.ready |= signalled;
        if !signalled {
            shape.waits += 1;
        }
        // A window that has not said so may not have drawn its first frame.
        let said = shape.ready || shape.waits >= PREVIEW_UNSAID;
        let Some(mut window) = host.window().filter(|_| said) else {
            if shape.waits >= PREVIEW_WAITS {
                self.leave_preview(true);
            }
            return;
        };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PREVIEW_TIMER);
        }
        window.veil(shape.frame);
        if self.animations_enabled {
            shape.mirror(preview::host::Mirror::new(self.hwnd, &window));
        }
        shape.window = Some(window);
        if std::mem::take(&mut shape.held)
            && let Some(path) = self.selected_preview_path()
        {
            let spec = self.preview_host.as_ref().and_then(preview::host::Host::spec);
            preview::Message::Switch.send(path, spec);
        }
        self.step_preview();
        request_frames();
    }

    /// One frame of the launcher's window as the preview's frame.
    fn step_preview(&mut self) {
        use preview::host::Stage;
        let animated = self.animations_enabled;
        let launcher = self.launcher_rect();
        let Some(shape) = &mut self.preview_shape else {
            return;
        };
        match shape.stage {
            Stage::Landed => return,
            // The preview has been on screen for a frame: its mirror can go.
            Stage::Landing => return self.tuck_under_preview(),
            // The mirror has been: the preview can.
            Stage::Lifting => {
                if let Some(window) = &shape.window {
                    window.hide();
                }
                shape.leave(shape.frame);
            }
            Stage::Entering | Stage::Leaving => {}
        }
        let (rect, done) = shape.step(launcher, animated);
        let leaving = shape.stage == Stage::Leaving;
        if self.outline != Some(rect) {
            self.outline = Some(rect);
            self.place_bounds(rect, false);
        }
        let Some(shape) = &mut self.preview_shape else {
            return;
        };
        shape.reflect((rect.right - rect.left, rect.bottom - rect.top), animated);
        let arrived = shape.arrived(animated);
        if arrived {
            // The real preview takes its mirror's place, on top of it.
            if let Some(window) = &shape.window {
                window.show(shape.frame);
            }
            shape.stage = Stage::Landing;
        }
        self.paint_now();
        if leaving && done {
            self.end_preview();
        } else if arrived && !animated {
            self.tuck_under_preview();
        }
    }

    /// The preview is on screen: the launcher's window stays beneath it for
    /// the keyboard, smaller and with no shadow of its own.
    fn tuck_under_preview(&mut self) {
        let inset = self.px(PREVIEW_TUCK);
        let Some(shape) = &mut self.preview_shape else {
            return;
        };
        shape.mirror(None);
        shape.stage = preview::host::Stage::Landed;
        let frame = shape.frame;
        crate::theme::round_corners(self.hwnd, false);
        self.place_bounds(
            RECT {
                left: frame.left + inset,
                top: frame.top + inset,
                right: frame.right - inset,
                bottom: frame.bottom - inset,
            },
            false,
        );
        self.paint_now();
    }

    /// Shrinks the frame back into the launcher. `ours` is whether Wisp
    /// closes the preview, rather than qlite having closed it.
    fn leave_preview(&mut self, ours: bool) {
        use preview::host::Stage;
        let animated = self.animations_enabled;
        let Some(shape) = &mut self.preview_shape else {
            return;
        };
        if matches!(shape.stage, Stage::Lifting | Stage::Leaving) {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PREVIEW_TIMER);
        }
        let seen = shape.window.is_some();
        if ours {
            if let Some(host) = &mut self.preview_host {
                host.close(seen);
            }
            if !seen {
                preview::Message::Close.send("", None);
            }
        } else {
            shape.mirror(None);
            if let Some(window) = shape.window.take() {
                window.restore();
            }
        }
        let frame = shape.frame;
        let landed = matches!(shape.stage, Stage::Landing | Stage::Landed);
        if landed {
            // Back to the frame's full shape, still beneath the preview.
            crate::theme::round_corners(self.hwnd, true);
            self.outline = Some(frame);
            self.place_bounds(frame, false);
        }
        let from = self.outline.unwrap_or_else(|| self.current_rect());
        let Some(shape) = &mut self.preview_shape else {
            return;
        };
        match &shape.window {
            // The preview shrinks as its mirror, once that has been on screen.
            Some(window) if landed && animated => {
                if !shape.mirrored() {
                    shape.mirror(preview::host::Mirror::new(self.hwnd, window));
                }
                shape.stage = Stage::Lifting;
                shape.reflect((frame.right - frame.left, frame.bottom - frame.top), animated);
            }
            _ => shape.leave(from),
        }
        self.paint_now();
        if animated {
            request_frames();
        } else {
            self.step_preview();
        }
    }

    /// The frame is the launcher again.
    fn end_preview(&mut self) {
        let Some(mut shape) = self.preview_shape.take() else {
            return;
        };
        shape.mirror(None);
        if let Some(window) = shape.window.take() {
            window.close();
        }
        self.preview = None;
        self.set_topmost(true);
        self.outline = None;
        self.apply_size();
        self.paint();
    }

    /// The launcher is going away: no way back for a preview in its frame.
    /// Returns whether there was one.
    fn drop_preview(&mut self) -> bool {
        self.preview_focused = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PREVIEW_TIMER);
            let _ = KillTimer(Some(self.hwnd), FOCUS_TIMER);
        }
        let shape = self.preview_shape.take();
        let Some(host) = self
            .preview_host
            .as_mut()
            .filter(|host| shape.is_some() || host.showing())
        else {
            return false;
        };
        match shape.and_then(|mut shape| shape.window.take()) {
            Some(window) => {
                host.close(true);
                window.close();
            }
            None => {
                host.close(false);
                preview::Message::Close.send("", None);
            }
        }
        crate::theme::round_corners(self.hwnd, true);
        let rect = self.launcher_rect();
        self.outline = Some(rect);
        self.place_bounds(rect, false);
        true
    }

    fn drain_index_events(&mut self) {
        let mut apps_changed = false;
        let mut icons_changed = false;
        while let Ok(event) = self.index_events.try_recv() {
            match event {
                IndexEvent::Apps(apps) => {
                    self.apps = apps;
                    apps_changed = true;
                }
                IndexEvent::Icons(icons) => {
                    self.icons.extend(icons);
                    icons_changed = true;
                }
            }
        }
        if apps_changed || icons_changed {
            self.update_dock_apps();
        }
        if apps_changed && self.visible {
            self.refresh_results();
        } else if icons_changed {
            self.invalidate();
        }
    }

    fn on_key(&mut self, vk: VIRTUAL_KEY, repeated: bool) -> bool {
        let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0 as i32) < 0 };
        let (ctrl, shift) = (down(VK_CONTROL), down(VK_SHIFT));
        if self.surface.is_some() && self.on_surface_key(vk, ctrl, shift) {
            self.restart_caret();
            return true;
        }
        // The preview is read from the launcher, which keeps the keyboard.
        let reads =
            matches!(vk, VK_PRIOR | VK_NEXT | VK_HOME | VK_END) || (ctrl && !shift && matches!(vk, VK_A | VK_C));
        if let Some(window) = self.preview_shape.as_ref().and_then(|shape| shape.window.as_ref())
            && reads
        {
            window.key(vk);
            return true;
        }
        let page = self.list_rows() as isize;
        let mut edited = false;
        match vk {
            VK_ESCAPE => {
                if self.preview_shape.is_some() {
                    self.leave_preview(true);
                } else if !self.leave_scope() {
                    self.hide();
                }
                return true;
            }
            VK_RETURN if repeated && self.keyword_mode().is_some() => return true,
            VK_RETURN => {
                self.activate(ctrl && shift);
                return true;
            }
            VK_UP => self.move_on_screen(-1, true),
            VK_DOWN => self.move_on_screen(1, true),
            VK_TAB if shift => {
                self.leave_scope();
            }
            VK_TAB => self.enter_scope(),
            VK_PRIOR => self.move_on_screen(-page, false),
            VK_NEXT => self.move_on_screen(page, false),
            VK_LEFT => self.editor.left(ctrl, shift),
            VK_RIGHT => self.editor.right(ctrl, shift),
            VK_HOME => self.editor.home(shift),
            VK_END => self.editor.end(shift),
            VK_BACK if self.scope.is_some() && self.editor.text().is_empty() => {
                self.leave_scope();
            }
            VK_BACK => edited = self.editor.backspace(ctrl),
            VK_DELETE => edited = self.editor.delete(ctrl),
            VK_A if ctrl => self.editor.select_all(),
            VK_C if ctrl && shift => self.copy_selected_path(),
            VK_C if ctrl => self.copy(),
            VK_X if ctrl && self.editor.has_selection() => {
                self.copy();
                self.editor.insert("");
                edited = true;
            }
            VK_V if ctrl => {
                if let Some(text) = system::get_clipboard(self.hwnd) {
                    edited = self.insert_query_text(&text.replace(['\r', '\n'], " "));
                }
            }
            VK_E if ctrl && shift => {
                self.reveal_selected();
                return true;
            }
            VK_Y if ctrl && !shift && !down(VK_MENU) => {
                if !repeated {
                    self.toggle_preview();
                }
                return true;
            }
            _ => return false,
        }
        self.editor.keep_after(self.keyword_prefix());
        if edited {
            self.armed = None;
            self.leave_preview(true);
            self.update_results();
        }
        // Also draws the launcher again.
        self.restart_caret();
        true
    }

    fn copy(&mut self) {
        let text = if self.editor.has_selection() {
            Some(self.editor.selected_text())
        } else {
            match self.results.get(self.selected) {
                Some(ResultItem {
                    kind: Kind::Calc,
                    title,
                    ..
                }) => Some(title.as_str()),
                _ => None,
            }
        };
        if let Some(text) = text {
            let _ = system::set_clipboard(self.hwnd, text);
        }
    }

    fn insert_query_text(&mut self, text: &str) -> bool {
        if self.scope.is_some() || self.surface.is_some() {
            self.editor.insert(text);
            true
        } else {
            keyword::insert(&mut self.editor, text, &self.launcher_plugins)
        }
    }

    fn on_char(&mut self, unit: u16) {
        if matches!(self.radios.phase, surface::radios::Phase::Password(_)) {
            if unit >= 32 && unit != 127 && self.radios.password.len() < 128 {
                self.radios.password.push(unit);
                self.update_surface();
            }
            return;
        }
        // Space presses the focused widget, unless it is part of a filter.
        if unit == u16::from(b' ') && self.surface.is_some() && self.editor.text().is_empty() {
            self.activate_surface();
            return;
        }
        if let Some(ch) = self.editor.decode_utf16(unit)
            && self.insert_query_text(ch.encode_utf8(&mut [0; 4]))
        {
            self.editor.keep_after(self.keyword_prefix());
            self.armed = None;
            self.leave_preview(true);
            self.update_results();
            self.restart_caret();
        }
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let y = y as f32 * 96.0 / self.dpi as f32;
        let sections = self.visible_sections();
        layout::row_at(y, &sections, self.search_height(&sections), self.bottom()).map(|row| self.scroll + row)
    }

    /// Moves the selection by `delta` rows on screen. At the bottom of the
    /// screen the list runs upward, so up moves to the next result.
    fn move_on_screen(&mut self, delta: isize, wrap: bool) {
        let delta = if self.bottom() { -delta } else { delta };
        self.move_selection(delta, wrap);
    }

    fn content_point(&self, x: i32, y: i32) -> (i32, i32) {
        if self.morph.is_none() {
            return (x, y);
        }
        let r = self.current_rect();
        let scale = self.dpi as f32 / 96.0;
        let (ox, oy) = crate::morph::content_offset_on(
            self.dock_edge(),
            (r.right - r.left) as f32,
            (r.bottom - r.top) as f32,
            self.launcher_width * scale,
            self.window_h() * scale,
        );
        ((x as f32 - ox).round() as i32, (y as f32 - oy).round() as i32)
    }

    fn on_mouse_move(&mut self, x: i32, y: i32) {
        // Nothing to select in a launcher that is closing.
        if !self.visible {
            return;
        }
        // Windows also sends mouse moves when the launcher moves under the cursor.
        // Compare screen positions so resizing and morphing keep the selection.
        let Some(position) = cursor_pos() else {
            return;
        };
        if !mouse_moved(&mut self.last_mouse, position) {
            return;
        }
        if self.surface.is_some() {
            if let Some(index) = self.widget_at(x, y) {
                self.focus_widget(index);
            }
            return;
        }
        if let Some(row) = self.row_at(y) {
            self.selection_moved = true;
            if row != self.selected {
                self.set_selection(row);
                self.invalidate();
            }
        }
    }

    fn on_click(&mut self, x: i32, y: i32, pressed: Option<&ResultPress>) {
        // The second click of a double-click lands on a launcher that the
        // first one closed, while it still shrinks back into the dock.
        if !self.visible {
            return;
        }
        if self.surface.is_some() {
            self.on_surface_click(x, y);
            return;
        }
        let Some((row, item)) = self.row_at(y).and_then(|row| Some((row, self.results.get(row)?))) else {
            return;
        };
        let Some(pressed) = pressed else { return };
        // A reply may replace the loading row between mouse down and mouse up.
        let same_target = match pressed.waiting_query {
            Some(id) => row == 0 && self.plugin_query.as_ref().is_some_and(|query| query.id == id),
            None => same_result(item, &pressed.item),
        };
        if same_target {
            self.selection_moved = true;
            self.set_selection(row);
            self.activate(false);
        }
    }

    fn restart_caret(&mut self) {
        self.caret_visible = true;
        unsafe {
            SetTimer(Some(self.hwnd), CARET_TIMER, GetCaretBlinkTime(), None);
        }
        self.invalidate();
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Draws this frame now. Once it is drawn, a WM_PAINT for the resize
    /// before it would only draw it again; a frame that is not stays due.
    fn paint_now(&mut self) {
        if self.paint() {
            unsafe {
                let _ = ValidateRect(Some(self.hwnd), None);
            }
        }
    }

    /// Returns whether the frame was drawn. If not, another is asked for.
    fn paint(&mut self) -> bool {
        let _span = util::perf::Span::new("paint");
        let log_started = crate::flicker_log::ticks();
        let expanded = self.morph_opacity();
        let (dock_opacity, opacity) = crate::morph::fades(expanded);
        if crate::morph::waits_for_dock(dock_opacity, self.dock.as_ref().is_some_and(Dock::busy)) {
            // The last frame stays up until the dock can draw its row again.
            crate::flicker_log::note(
                crate::flicker_log::Event::FrameHeld,
                [(dock_opacity * 1000.0) as i32, 0, 0, 0, 0],
            );
            self.invalidate();
            return false;
        }
        let dock_light = 1.0 - expanded;
        // While the dock shows, even at rest, the glass is the dock's. The open
        // launcher may have fitted its glass to what it covers, so it eases
        // into the dock's on the way back.
        let palette = (expanded < 1.0)
            .then(|| self.dock.as_ref()?.painted_palette())
            .flatten()
            .map_or(self.palette, |dock| Palette::between(&dock, &self.palette, expanded));
        let sections = self.visible_sections();
        let cover = self.preview_shape.as_ref().map(|shape| {
            // The content stays where the launcher is, as the window grows around it.
            let (at, home) = (
                self.outline.unwrap_or_else(|| self.current_rect()),
                self.launcher_rect(),
            );
            let scale = self.dpi as f32 / 96.0;
            Cover {
                fill: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                    a: shape.shown,
                    ..shape.fill
                },
                origin: ((home.left - at.left) as f32 / scale, (home.top - at.top) as f32 / scale),
            }
        });
        // Under an opaque cover there is nothing to draw.
        let opacity = if cover.as_ref().is_some_and(|cover| cover.fill.a >= 1.0) {
            0.0
        } else {
            opacity
        };
        let content_size = (self.morph.is_some() || cover.is_some()).then(|| {
            let height = if self.surface.is_some() {
                self.window_h()
            } else {
                self.search_height(&sections)
            };
            (self.launcher_width, height)
        });
        let edge = self.dock_edge();
        // In keyword mode the chip stands for `keyword `, so only the rest shows.
        let prefix = self.keyword_prefix();
        let full = self.editor.text();
        let text = &full[prefix..];
        let now = Instant::now();
        let frame = Frame {
            palette: &palette,
            width: self.launcher_width,
            text,
            caret: util::utf16_offset(text, self.editor.caret().saturating_sub(prefix)),
            anchor: util::utf16_offset(text, self.editor.anchor().saturating_sub(prefix)),
            caret_visible: self.caret_visible,
            placeholder: if self.scope.is_some() || self.surface.is_some() {
                "Filter"
            } else if prefix > 0 {
                ""
            } else {
                PLACEHOLDER
            },
            chip: match (&self.scope, &self.surface) {
                (_, Some(open)) => self.surfaces.specs.get(open.index).map(|spec| spec.title.as_str()),
                (Some(scope), None) => Some(scope.title.as_str()),
                (None, None) if prefix > 0 => {
                    keyword::find(full, &self.launcher_plugins).map(|(provider, _)| provider.name.as_str())
                }
                (None, None) => None,
            },
            scoped: self.scope.is_some() || self.surface.is_some(),
            results: &self.results,
            selected: self.selected,
            highlight: self.highlight.map_or(0.0, |glide| glide.value(now)),
            rows_shift: self.rows_shift.map_or(0.0, |glide| glide.value(now)),
            arrival: self.arrival.map_or(1.0, |fade| fade.value(now)),
            scroll: self.scroll,
            rows: sections.len(),
            sections,
            icons: &self.icons,
            surface: self.surface.as_ref().map(|open| SurfaceFrame {
                widgets: &open.widgets,
                slider_positions: {
                    let now = Instant::now();
                    open.slides.map(|s| s.map(|s| s.position(now)))
                },
                rects: &open.rects,
                focus: open.focus,
                stop: open.stop,
                scroll: open.scroll,
                view_h: self.view_height(),
            }),
            bottom: self.bottom(),
            edge,
            opacity,
            dock_opacity,
            dock_light,
            content_size,
            cover,
            preview_hint: preview::available()
                && self.preview_shape.is_none()
                && self.selected_preview_path().is_some(),
        };
        let outline = self.outline;
        // Only called while the dock still shows through.
        let drawn = self.renderer.draw(self.hwnd, &frame, |rt, part| {
            if let Some(dock) = &mut self.dock {
                if let DockPart::Light = part {
                    return dock.light_on(rt, dock_light);
                }
                let size = unsafe { rt.GetSize() };
                let rect = dock.resting_rect();
                let scale = self.dpi as f32 / 96.0;
                let (width, height) = (
                    (rect.right - rect.left) as f32 / scale,
                    (rect.bottom - rect.top) as f32 / scale,
                );
                let (mut x, mut y) = crate::morph::content_offset_on(edge, size.width, size.height, width, height);
                // Along the dock the row stays about its resting place: the
                // window's own middle moves by half a pixel as it is resized.
                let zoom = if edge.vertical() {
                    y = outline.map_or(y, |at| (rect.top - at.top) as f32 / scale);
                    crate::morph::row_scale(size.height, height)
                } else {
                    x = outline.map_or(x, |at| (rect.left - at.left) as f32 / scale);
                    crate::morph::row_scale(size.width, width)
                };
                let centre = windows_numerics::Vector2 {
                    X: x + width / 2.0,
                    Y: y + height / 2.0,
                };
                unsafe {
                    rt.SetTransform(
                        &(windows_numerics::Matrix3x2::translation(x, y)
                            * windows_numerics::Matrix3x2::scale_around(zoom, zoom, centre)),
                    );
                }
                let result = dock.draw_on(rt);
                unsafe {
                    rt.SetTransform(&windows_numerics::Matrix3x2::identity());
                }
                result
            } else {
                Ok(())
            }
        });
        if let Err(e) = &drawn {
            eprintln!("could not draw launcher: {e}");
            if crate::draw_guard::retry() {
                self.invalidate();
            }
        }
        if crate::flicker_log::ON {
            let mut client = RECT::default();
            unsafe {
                let _ = GetClientRect(self.hwnd, &mut client);
            }
            crate::flicker_log::note(
                crate::flicker_log::Event::LauncherPaint,
                [
                    crate::flicker_log::micros_since(log_started),
                    client.right,
                    client.bottom,
                    (dock_opacity * 1000.0) as i32,
                    (opacity * 1000.0) as i32,
                ],
            );
        }
        drawn.is_ok()
    }

    fn on_tray_command(&mut self, cmd: u32) {
        match cmd {
            tray::CMD_OPEN => self.show(),
            tray::CMD_RESCAN => {
                self.indexer.rescan();
                self.last_scan = Instant::now();
            }
            tray::CMD_SETTINGS => {
                if let Err(error) = launch::settings(false) {
                    tray::notify(self.hwnd, "Could not open Settings", &error.message(), true);
                }
            }
            tray::CMD_CONFIG => {
                let path = Config::path();
                let path = path.to_string_lossy();
                // Notepad can edit the config if Windows cannot open .toml files.
                if launch::open(&path).is_err() {
                    let _ = launch::notepad(&path);
                }
            }
            tray::CMD_FLICKER_LOG => match crate::flicker_log::save(&util::data_dir()) {
                Ok(_) => tray::notify(
                    self.hwnd,
                    "Flicker log saved",
                    &format!("{} is next to the config file.", crate::flicker_log::FILE),
                    false,
                ),
                Err(error) => tray::notify(self.hwnd, "Could not save the flicker log", &error.to_string(), true),
            },
            tray::CMD_AUTOSTART => {
                if let Err(e) = system::set_autostart(!system::autostart_enabled()) {
                    tray::notify(self.hwnd, "Could not change Start with Windows", &e.message(), true);
                }
            }
            // Defer destruction until this handler releases the launcher borrow.
            // WM_DESTROY needs to borrow the launcher for shutdown.
            tray::CMD_QUIT => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_APP_QUIT, WPARAM(0), LPARAM(0));
            },
            _ => {}
        }
    }

    /// Reloads the surface library, reporting new problems with the user's files.
    fn load_surfaces(&mut self) {
        let _span = util::perf::Span::new("surfaces");
        self.surfaces.reload();
        let new: Vec<&str> = self
            .surfaces
            .errors
            .iter()
            .filter(|e| !self.surface_errors.contains(e))
            .map(String::as_str)
            .collect();
        if !new.is_empty() {
            tray::notify(self.hwnd, "Wisp surfaces", &new.join("\n"), true);
        }
        self.surface_errors.clone_from(&self.surfaces.errors);
    }

    /// The index of the surface titled `title`, such as "Now".
    fn surface_named(&self, title: &str) -> Option<usize> {
        self.surfaces.specs.iter().position(|spec| spec.title == title)
    }

    fn open_surface(&mut self, index: usize) {
        let Some(spec) = self.surfaces.specs.get(index) else {
            return;
        };
        let live_now = spec.parts.iter().any(|part| matches!(part, surface::Part::Quick)) && !capture::active();
        if spec
            .parts
            .iter()
            .any(|part| matches!(part, surface::Part::Quick | surface::Part::Brightness))
        {
            self.commands.request_brightness();
        }
        // Whether this is the Wi-Fi list, the Bluetooth list or neither.
        let radio = spec.parts.iter().find_map(|part| match part {
            surface::Part::Networks => Some(true),
            surface::Part::Devices => Some(false),
            _ => None,
        });
        self.leave_scope();
        // A pending keyword open must not fire into the surface.
        self.clear_plugin_query();
        let parent = surface::parent_index(&self.surfaces.specs, self.surface.as_ref().map(|s| s.index), index);
        let parent_focus = self
            .surface
            .as_ref()
            .filter(|s| Some(s.index) == parent)
            .and_then(|s| s.widgets.get(s.focus))
            .map(|w| w.id.clone());
        let query = self
            .surface
            .as_ref()
            .map(|s| s.query.clone())
            .unwrap_or_else(|| self.editor.text().to_string());
        self.radios.close();
        if let Some(wifi) = radio {
            self.radios.open(wifi, self.hwnd, WM_APP_COMMANDS);
        }
        let height_before = self.window_h();
        self.surface = Some(OpenSurface {
            live: None,
            slides: [None; 2],
            index,
            parent,
            parent_focus,
            now_height: self.now_height(parent),
            widgets: Vec::new(),
            rects: Vec::new(),
            focus: 0,
            stop: 0,
            scroll: 0.0,
            query,
        });
        if live_now {
            commands::audio::notify_now_level_changes(self.hwnd);
            let power = unsafe {
                RegisterPowerSettingNotification(HANDLE(self.hwnd.0), &BRIGHTNESS_GUID, DEVICE_NOTIFY_WINDOW_HANDLE)
            };
            self.surface.as_mut().unwrap().live = Some(NowNotifications(power.ok()));
        }
        self.editor.set_text("");
        self.results.clear();
        self.set_selection(self.selected);
        self.update_surface();
        if self.window_h() != height_before {
            self.apply_size();
        }
        if radio.is_none() {
            self.commands.refresh();
        }
        unsafe {
            SetTimer(Some(self.hwnd), SURFACE_TIMER, SURFACE_REFRESH_MS, None);
        }
        self.bring_in();
        self.invalidate();
    }

    /// Fades in what now stands below the query box. A launcher that is
    /// opening brings in all of its contents already.
    fn bring_in(&mut self) {
        let opening = self.morph.as_ref().is_some_and(|morph| morph.opacity() < 1.0);
        if !self.visible || !self.animations_enabled || opening {
            return;
        }
        let (length, curve) = (crate::motion::QUICK, crate::motion::Curve::Enter);
        self.arrival = Some(crate::motion::Tween::new(Instant::now(), 0.0, 1.0, length, curve));
        request_frames();
    }

    /// Returns to the results the surface was opened from. Returns false if no surface is open.
    fn leave_surface(&mut self) -> bool {
        let Some(mut open) = self.surface.take() else {
            return false;
        };
        open.live = None;
        self.radios.close();
        if let Some(parent) = open.parent {
            self.editor.set_text(&open.query);
            self.open_surface(parent);
            if let Some(id) = open.parent_focus
                && let Some(index) = self
                    .surface
                    .as_ref()
                    .and_then(|s| s.widgets.iter().position(|w| w.id == id))
            {
                self.focus_widget(index);
            }
            return true;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SURFACE_TIMER);
        }
        self.editor.set_text(&open.query);
        self.update_results();
        self.bring_in();
        true
    }

    /// Resolves the open surface against the latest state, keeping the focus
    /// on the same widget.
    fn update_surface(&mut self) {
        let height = self.window_h();
        let accepts = NOW_SLIDERS.map(|slot| self.accepts_slider(slot));
        let now_height = self.now_height(self.surface.as_ref().and_then(|open| open.parent));
        let Some(index) = self.surface.as_ref().map(|open| open.index) else {
            return;
        };
        let has_quick = self
            .surfaces
            .specs
            .get(index)
            .is_some_and(|spec| spec.parts.iter().any(|part| matches!(part, surface::Part::Quick)));
        let sound = self.surfaces.specs.get(index).is_some_and(|spec| spec.title == "Sound");
        let query = self.editor.text().to_string();
        let mut widgets = if self.radios.wifi.is_some() {
            self.radios.widgets(&query)
        } else if let Some(spec) = self.surfaces.specs.get(index) {
            surface::resolve(spec, &self.command_state, &query)
        } else {
            return;
        };
        if has_quick && self.radios.wifi.is_none() {
            self.append_plugin_tiles(&mut widgets, &query);
        }
        let Some(open) = &mut self.surface else {
            return;
        };
        let focused = open
            .widgets
            .get(open.focus)
            .map(|w| (w.id.clone(), w.command_at(open.stop).cloned()));
        if open.live.is_some() {
            for (i, slot) in NOW_SLIDERS.into_iter().enumerate() {
                let value = |widgets: &[Widget]| {
                    widgets.iter().find_map(|widget| match widget.input {
                        Input::Slider { value, .. } if widget.quick == Some(slot) => Some(value),
                        _ => None,
                    })
                };
                let (old, new) = (value(&open.widgets), value(&widgets));
                if old != new {
                    let prior = open.slides[i];
                    let next = old.zip(new).filter(|_| accepts[i] && self.animations_enabled);
                    open.slides[i] = next.map(|(from, to)| Slide::retarget(prior, from, to, Instant::now()));
                }
            }
        }
        open.widgets = widgets;
        if sound
            && open
                .parent
                .and_then(|index| self.surfaces.specs.get(index))
                .is_some_and(|parent| parent.title == "Now")
        {
            open.widgets.push(surface::back_widget());
        }
        // Without art, the app's icon. A logo in place of art is often the
        // browser's, not the site's, so neither shows and the note does.
        if let Some(Some(media)) = &self.command_state.media
            && media.art.is_none()
            && !media.logo
            && let Some(app) = crate::indexer::find_app(&self.apps, &media.source_id, &media.app)
            && let Some(widget) = open
                .widgets
                .iter_mut()
                .find(|w| w.quick == Some(surface::quick::Slot::Media))
        {
            widget.icon = Some(app.id.clone());
        }
        if let Some(armed) = &self.armed {
            let label = open
                .widgets
                .iter()
                .find(|w| w.activate(0) == Some(Action::Command(armed.clone())))
                .map(|w| w.label.clone());
            if let Some(label) = label
                && let Some(hint) = open
                    .widgets
                    .iter_mut()
                    .find(|w| w.quick == Some(surface::quick::Slot::Hint))
            {
                hint.label = format!("Press Enter again to {}", label.to_lowercase());
                hint.detail = "confirm".into();
            }
        }
        open.rects = nav::layout(&open.widgets, crate::render::surface_width_for(self.launcher_width));
        open.now_height = now_height;
        let same = focused
            .as_ref()
            .and_then(|(id, _)| open.widgets.iter().position(|w| &w.id == id));
        let moved = match same {
            Some(index) => {
                open.focus = index;
                // Options can reorder, such as the default output moving first.
                let widget = &open.widgets[index];
                if let Some(stop) = focused.and_then(|(_, command)| widget.stop_of(&command?)) {
                    open.stop = stop;
                }
                open.stop = open.stop.min(widget.stops().saturating_sub(1));
                false
            }
            None => {
                open.focus = surface::first_control(&open.widgets);
                open.stop = open.widgets.get(open.focus).map_or(0, Widget::first_stop);
                true
            }
        };
        self.results.clear();
        // A brightness row that comes or goes changes the Now grid's height.
        if self.window_h() != height && self.visible {
            self.apply_size();
        }
        // Keep a scroll position the user chose unless the focus moved.
        if moved {
            self.scroll_surface_to_focus();
        } else {
            self.clamp_surface_scroll();
        }
        self.invalidate();
    }

    fn clamp_surface_scroll(&mut self) {
        let view_h = self.view_height();
        if let Some(open) = &mut self.surface {
            let max = (nav::content_height(&open.rects) - view_h).max(0.0);
            open.scroll = open.scroll.clamp(0.0, max);
        }
    }

    /// A surface's height: the list's, or for the Now grid exactly what the
    /// grid needs, as far as the screen has room, whatever the result count.
    fn view_height(&self) -> f32 {
        let list = self.list_rows() as f32 * layout::ROW_H;
        let room = self.rows_that_fit as f32 * layout::ROW_H;
        match &self.surface {
            Some(open) if open.widgets.iter().any(|w| w.quick.is_some()) => nav::content_height(&open.rects).min(room),
            Some(OpenSurface {
                now_height: Some(height),
                ..
            }) => height.min(room),
            _ => list,
        }
    }

    /// The Now panel's height if `parent`, the surface a submenu opened from,
    /// is Now. Its submenus (Wi-Fi, Bluetooth, Sound) keep that height rather
    /// than the search's row count.
    fn now_height(&mut self, parent: Option<usize>) -> Option<f32> {
        parent
            .and_then(|index| self.surfaces.specs.get(index))
            .is_some_and(|spec| spec.parts.iter().any(|part| matches!(part, surface::Part::Quick)))
            .then(|| {
                let now = self.now_widgets("");
                nav::content_height(&nav::layout(
                    &now,
                    crate::render::surface_width_for(self.launcher_width),
                ))
            })
    }

    /// The Now panel's widgets: the built-in grid, then one tile per tile a
    /// running plugin shows.
    fn now_widgets(&mut self, filter: &str) -> Vec<Widget> {
        let mut widgets = surface::quick::widgets(&self.command_state);
        self.append_plugin_tiles(&mut widgets, filter);
        widgets
    }

    /// Adds a widget per Now tile a running plugin shows, keeping those that
    /// match the surface filter.
    fn append_plugin_tiles(&mut self, widgets: &mut Vec<Widget>, filter: &str) {
        let tiles = self.dock.as_ref().map(Dock::plugin_tiles).unwrap_or_default();
        let filter = filter.trim().to_lowercase();
        for (slot, entry) in tiles.iter().enumerate() {
            let Ok(slot) = u8::try_from(slot) else { break };
            let widget = self.plugin_tile_widget(entry, slot);
            if widget.matches(&filter) {
                widgets.push(widget);
            }
        }
    }

    fn plugin_tile_widget(&mut self, entry: &crate::plugins::TileEntry, slot: u8) -> Widget {
        let tile = &entry.view;
        let detail = match &tile.state {
            wisp_plugin_api::TileState::Off => "Off".to_string(),
            wisp_plugin_api::TileState::On => "On".to_string(),
            wisp_plugin_api::TileState::Value(value) => value.as_str().to_string(),
        };
        let input = match tile.action {
            Some(action) if tile.enabled => Input::Toggle {
                on: matches!(tile.state, wisp_plugin_api::TileState::On),
                command: Command::PluginTile {
                    plugin: entry.plugin,
                    tile: entry.index.index() as u8,
                    action,
                },
            },
            _ => Input::Disabled,
        };
        let (icon, glyph) = self.plugin_tile_icon(entry.plugin, tile.icon.as_ref());
        let mut widget = Widget::new(tile.label.as_str(), detail, glyph, input);
        widget.id = format!("plugin-tile:{}/{}", entry.plugin.as_str(), entry.index.index());
        widget.quick = Some(Slot::Plugin(slot));
        widget.icon = icon;
        widget
    }

    fn plugin_tile_icon(
        &mut self,
        plugin: crate::plugins::Id,
        icon: Option<&wisp_plugin_api::Icon>,
    ) -> (Option<String>, &'static str) {
        use wisp_plugin_api::Icon;
        const GENERIC: &str = "\u{ECAA}";
        match icon {
            Some(Icon::App(id)) => {
                let key = self
                    .icons
                    .get_key_value(id.as_str())
                    .map(|(key, _)| key.clone())
                    .or_else(|| {
                        self.icons
                            .keys()
                            .find(|key| key.eq_ignore_ascii_case(id.as_str()))
                            .cloned()
                    });
                (key, GENERIC)
            }
            Some(icon @ (Icon::Custom(id) | Icon::CustomAccent(id))) => {
                let Some(bitmap) = self.dock.as_ref().and_then(|dock| dock.plugin_icon(plugin, *id)) else {
                    return (None, GENERIC);
                };
                let color = if matches!(icon, Icon::CustomAccent(_)) {
                    self.palette.accent
                } else {
                    self.palette.icon
                };
                let tint = [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as u8);
                let key = format!(
                    "plugin:{}:{}:{:x}:{:02x}{:02x}{:02x}",
                    plugin.as_str(),
                    id,
                    bitmap.digest(),
                    tint[0],
                    tint[1],
                    tint[2]
                );
                if !self.icons.contains_key(&key) {
                    self.icons
                        .insert(key.clone(), std::sync::Arc::new(bitmap.icon_pixels(tint)));
                }
                (Some(key), GENERIC)
            }
            Some(icon) => (None, crate::plugins::icon_glyph(icon)),
            None => (None, GENERIC),
        }
    }

    fn plugin_notification_activate(&mut self, plugin: crate::plugins::Id, generation: u64, action: u16) {
        if let Some(dock) = &self.dock {
            dock.plugin_notification_activate(plugin, generation, action);
        }
        if self.surface.is_some() {
            self.update_surface();
        }
    }

    fn scroll_surface_to_focus(&mut self) {
        let view_h = self.view_height();
        if let Some(open) = &mut self.surface {
            let max = (nav::content_height(&open.rects) - view_h).max(0.0);
            if let Some(rect) = open.rects.get(open.focus) {
                open.scroll = nav::scroll_to(rect, open.scroll, view_h);
            }
            open.scroll = open.scroll.clamp(0.0, max);
        }
    }

    fn focus_widget(&mut self, index: usize) {
        let Some(open) = &mut self.surface else {
            return;
        };
        if index == open.focus || index >= open.widgets.len() {
            return;
        }
        open.focus = index;
        open.stop = open.widgets[index].first_stop();
        self.scroll_surface_to_focus();
        self.invalidate();
    }

    /// Handles keys while a surface is open. Returns false for keys that edit the filter.
    fn on_surface_key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
        if let surface::radios::Phase::Password(name) = &self.radios.phase {
            let name = name.clone();
            match vk {
                VK_ESCAPE => {
                    self.radios.phase.cancel();
                    self.radios.password.fill(0);
                    self.radios.password.clear();
                }
                VK_BACK => {
                    if let Some(last) = self.radios.password.pop()
                        && (0xDC00..=0xDFFF).contains(&last)
                    {
                        self.radios.password.pop();
                    }
                }
                VK_V if ctrl => {
                    if let Some(text) = system::get_clipboard(self.hwnd) {
                        self.radios.password.extend(
                            text.chars()
                                .filter(|c| !c.is_control())
                                .collect::<String>()
                                .encode_utf16()
                                .take(128 - self.radios.password.len()),
                        );
                    }
                }
                VK_RETURN if !self.radios.password.is_empty() => {
                    if let Some(mut network) = self
                        .radios
                        .networks
                        .as_ref()
                        .and_then(|n| n.list.iter().find(|n| n.name == name))
                        .cloned()
                    {
                        network.profile = None;
                        let password = String::from_utf16_lossy(&self.radios.password);
                        self.radios.password.fill(0);
                        self.radios.password.clear();
                        self.radios.phase.submit(true);
                        self.radios.start(
                            surface::radios::Job::Network(network, Some(password)),
                            self.hwnd,
                            WM_APP_COMMANDS,
                        );
                    }
                }
                _ => {}
            }
            self.update_surface();
            return true;
        }
        let Some(open) = &self.surface else {
            return false;
        };
        let count = open.widgets.len();
        let focus = open.focus;
        match vk {
            VK_ESCAPE => {
                self.leave_surface();
            }
            VK_BACK if self.editor.text().is_empty() => {
                self.leave_surface();
            }
            VK_RETURN => self.activate_surface(),
            VK_TAB if count > 0 => {
                let next = if shift { focus + count - 1 } else { focus + 1 } % count;
                self.focus_widget(next);
            }
            VK_UP | VK_DOWN => {
                let direction = if vk == VK_UP { Direction::Up } else { Direction::Down };
                if let Some(next) = nav::control_neighbour(&open.widgets, &open.rects, focus, direction) {
                    self.focus_widget(next);
                }
            }
            VK_LEFT | VK_RIGHT => {
                let step: i32 = if vk == VK_LEFT { -1 } else { 1 };
                let Some(widget) = open.widgets.get(focus) else {
                    return true;
                };
                match &widget.input {
                    Input::Slider { value, target, .. } => {
                        let by = if ctrl { 1 } else { surface::STEP } as i32;
                        let value = (*value as i32 + step * by).clamp(0, 100) as u32;
                        self.run_command(target.command(value));
                    }
                    Input::Choice { .. } | Input::Buttons { .. }
                        if (0..widget.stops() as i32).contains(&(open.stop as i32 + step)) =>
                    {
                        if let Some(open) = &mut self.surface {
                            open.stop = (open.stop as i32 + step) as usize;
                        }
                        self.invalidate();
                    }
                    _ => {
                        let direction = if step < 0 { Direction::Left } else { Direction::Right };
                        if let Some(next) = nav::control_neighbour(&open.widgets, &open.rects, focus, direction) {
                            self.focus_widget(next);
                        }
                    }
                }
            }
            VK_PRIOR | VK_NEXT => {
                let page = self.view_height();
                self.scroll_surface(if vk == VK_PRIOR { -page } else { page });
            }
            _ => return false,
        }
        true
    }

    /// Runs what the focused widget does, such as switching Wi-Fi off.
    fn activate_surface(&mut self) {
        let Some(open) = &self.surface else {
            return;
        };
        let Some(widget) = open.widgets.get(open.focus) else {
            return;
        };
        if let Some(action) = widget.activate(open.stop) {
            let label = widget.label.clone();
            self.perform(&action, &label, Kind::Command, false);
        }
    }

    fn select_radio(&mut self, id: &str) {
        use surface::radios::{Job, Phase};
        if self.radios.busy() || matches!(self.radios.phase, Phase::Password(_)) {
            return;
        }
        if self.radios.wifi == Some(true) {
            let network = self
                .radios
                .networks
                .as_ref()
                .and_then(|n| n.list.iter().find(|n| n.name == id))
                .cloned();
            if let Some(network) = network
                && self.radios.phase.select(&network)
            {
                self.radios
                    .start(Job::Network(network, None), self.hwnd, WM_APP_COMMANDS);
            }
        } else if let Some(device) = self.radios.devices.iter().find(|d| d.id == id).cloned() {
            if matches!(&self.radios.phase, Phase::Failed(failed, _) if failed == id) {
                let _ = launch::open("ms-settings:bluetooth");
            } else if let Some(endpoint) = device.audio_id {
                self.radios.phase = Phase::Pending(device.id);
                self.radios
                    .start(Job::Audio(endpoint, !device.connected), self.hwnd, WM_APP_COMMANDS);
            } else {
                let _ = launch::open("ms-settings:bluetooth");
            }
        }
        self.update_surface();
    }

    /// Converts window pixels to DIPs relative to the surface's top-left corner.
    fn surface_point(&self, x: i32, y: i32) -> Option<(f32, f32)> {
        let open = self.surface.as_ref()?;
        let scale = 96.0 / self.dpi as f32;
        let view_h = self.view_height();
        let height = layout::LIST_TOP + view_h + layout::LIST_PAD;
        let (ox, oy) = crate::render::surface_origin(self.bottom(), height, view_h);
        let (x, y) = (x as f32 * scale, y as f32 * scale);
        if y < oy || y > oy + view_h {
            return None;
        }
        Some((x - ox, y - oy + open.scroll))
    }

    fn widget_at(&self, x: i32, y: i32) -> Option<usize> {
        let (sx, sy) = self.surface_point(x, y)?;
        self.surface.as_ref()?.rects.iter().position(|r| r.contains(sx, sy))
    }

    fn on_surface_click(&mut self, x: i32, y: i32) {
        let Some(index) = self.widget_at(x, y) else {
            return;
        };
        self.focus_widget(index);
        let scale = 96.0 / self.dpi as f32;
        let stop = self
            .renderer
            .stop_at(x as f32 * scale, y as f32 * scale)
            .filter(|(widget, _)| *widget == index)
            .map(|(_, stop)| stop);
        if self.surface_point(x, y).is_none() {
            return;
        }
        let Some(open) = &mut self.surface else {
            return;
        };
        match &open.widgets[index].input {
            Input::Slider { .. } => {
                // A press on the track starts a drag instead; this is the
                // speaker or the name, which mutes as Enter does.
                if let Some(Action::Command(command)) = open.widgets[index].activate(0) {
                    self.run_command(command);
                }
            }
            Input::Choice { .. } | Input::Buttons { .. } => {
                if let Some(stop) = stop {
                    open.stop = stop;
                    self.activate_surface();
                }
            }
            _ => self.activate_surface(),
        }
    }

    /// Starts dragging a slider pressed at window point (`x`, `y`): it jumps
    /// to the press and follows the mouse until the button comes up.
    fn press_slider(&mut self, x: i32, y: i32) -> bool {
        let Some(index) = self.widget_at(x, y) else {
            return false;
        };
        let Some(open) = &self.surface else {
            return false;
        };
        let widget = &open.widgets[index];
        if !matches!(widget.input, Input::Slider { .. }) {
            return false;
        }
        // The speaker and the name are not the track: a click there mutes.
        let Some((sx, _)) = self.surface_point(x, y) else {
            return false;
        };
        if sx < nav::slider_track(&open.rects[index], widget.quick.is_some()).0 - SLIDER_GRAB {
            return false;
        }
        self.slider_drag = Some((widget.id.clone(), None));
        if let Some(i) = NOW_SLIDERS.iter().position(|slot| widget.quick == Some(*slot)) {
            self.surface.as_mut().unwrap().slides[i] = None;
        }
        self.focus_widget(index);
        self.drag_slider(x);
        true
    }

    /// Moves the dragged slider to window x coordinate `x`, which may be
    /// outside the slider or the window.
    fn drag_slider(&mut self, x: i32) {
        let (Some((id, sent)), Some(open)) = (&self.slider_drag, &self.surface) else {
            return;
        };
        let Some(index) = open.widgets.iter().position(|w| &w.id == id) else {
            return;
        };
        let Input::Slider { value, muted, target } = &open.widgets[index].input else {
            return;
        };
        let sx = x as f32 * 96.0 / self.dpi as f32 - layout::PAD;
        let new = nav::slider_value(&open.rects[index], sx, open.widgets[index].quick.is_some());
        // Compare with the value last sent, not the shown one, which a device
        // that snaps to coarse steps can move back. The first press also
        // unmutes, even at the shown value.
        let changed = match sent {
            Some(sent) => new != *sent,
            None => new != *value || (*muted && new > 0),
        };
        if changed {
            let command = target.command(new);
            if let Some((_, sent)) = &mut self.slider_drag {
                *sent = Some(new);
            }
            self.run_command(command);
        }
    }

    /// Wheel `delta` scrolls an open surface by whole pixels, so its text
    /// stays sharp, or moves the selection a result a notch.
    fn on_wheel(&mut self, delta: i32) {
        // A closing launcher keeps the pointer until its morph ends.
        if !self.visible {
            return;
        }
        if self.surface.is_some() {
            let pixels = self.wheel.steps(delta, self.px(SURFACE_NOTCH));
            self.scroll_surface(-pixels as f32 * 96.0 / self.dpi as f32);
        } else {
            let results = self.wheel.steps(delta, 1);
            // One at a time, so a fast flick slides the list along too.
            for _ in 0..results.unsigned_abs() {
                self.move_on_screen(-results.signum() as isize, false);
            }
        }
    }

    /// Scrolls the open surface `by` DIPs, as far as it goes.
    fn scroll_surface(&mut self, by: f32) {
        let view_h = self.view_height();
        let Some(open) = &mut self.surface else {
            return;
        };
        let max = (nav::content_height(&open.rects) - view_h).max(0.0);
        let scroll = (open.scroll + by).clamp(0.0, max);
        if scroll != open.scroll {
            open.scroll = scroll;
            self.invalidate();
        }
    }

    fn surface_tick(&mut self) {
        if self.visible && self.surface.is_some() {
            if self.radios.wifi.is_some() {
                self.radios.take();
                self.radios.refresh(self.hwnd, WM_APP_COMMANDS);
            } else {
                self.commands.refresh();
            }
            // The clock changes without new state.
            self.update_surface();
        }
    }

    /// Each step can wait on Explorer or another thread, so a trace times
    /// them apart.
    fn shutdown(&mut self) {
        crate::minimize::clear();
        // qlite gets its window back as it made it.
        if let Some(window) = self.preview_shape.take().and_then(|mut shape| shape.window.take()) {
            window.close();
        }
        self.surface = None;
        if let Err(error) = self.commands.shutdown() {
            eprintln!("Could not restore Power saver: {error}");
        }
        {
            let _span = util::perf::Span::new("quit_win_key");
            self.win_key_hook = None;
        }
        {
            let _span = util::perf::Span::new("quit_dock");
            self.dock = None;
        }
        if let Some(hook) = self.minimize_hook.take() {
            let _span = util::perf::Span::new("quit_minimize_hook");
            hook.close();
        }
        {
            let _span = util::perf::Span::new("quit_taskbar");
            if let Some(Err(e)) = self.taskbar.take().map(TaskbarWorker::shutdown) {
                eprintln!("could not restore the taskbar: {e}");
            }
        }
        // Removed last, so Windows works the work area out again from the
        // restored taskbar and the remaining app bars. Waits, so the space
        // is back before Wisp exits.
        for space in [self.pending_dock_space.take(), self.dock_space.take()]
            .into_iter()
            .flatten()
        {
            let _span = util::perf::Span::new("quit_dock_space");
            space.close();
        }
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.hwnd);
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
            let _ = UnregisterHotKey(Some(self.hwnd), DOCK_HOTKEY_ID);
            for entry in self.plugin_hotkeys.drain(..) {
                let _ = UnregisterHotKey(Some(self.hwnd), entry.id);
            }
        }
        let _span = util::perf::Span::new("quit_tray_icon");
        tray::remove(self.hwnd);
    }
}

fn loword(v: usize) -> u32 {
    (v & 0xFFFF) as u32
}

fn mouse_pos(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    )
}

fn cursor_pos() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok().map(|()| (point.x, point.y))
}

fn mouse_moved(last: &mut Option<(i32, i32)>, position: (i32, i32)) -> bool {
    last.replace(position).is_some_and(|previous| previous != position)
}

// Run OLE without borrowing the launcher: its modal loop dispatches window messages.
fn run_drag(hwnd: HWND, payload: Payload) {
    unsafe {
        let _ = ReleaseCapture();
    }
    let Ok(data) = payload.data_object() else {
        return;
    };
    let _ = payload.set_image(&data);
    DRAGGING.with(|d| d.set(true));
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    let effect = unsafe { SHDoDragDrop(Some(hwnd), &data, None, payload.effect()) };
    // Restore the same query on cancellation. A completed drop uses the normal
    // hide path, including the return morph into the dock.
    with_launcher(|l| {
        if effect.is_ok_and(|effect| effect != DROPEFFECT_NONE) {
            l.hide();
        }
        if l.visible || l.morph.is_some() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                if l.visible {
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(Some(hwnd));
                }
            }
            l.invalidate();
        }
    });
    DRAGGING.with(|d| d.set(false));
}

fn replay_pending_messages() {
    loop {
        let next = PENDING_MESSAGES.with(|q| q.borrow_mut().pop());
        let Some((hwnd, msg, wp, lp)) = next else {
            break;
        };
        unsafe {
            let _ = PostMessageW(Some(hwnd), msg, wp, lp);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_WINDOWPOSCHANGED {
        // The message's own lparam.
        unsafe { crate::flicker_log::moved(None, lparam) };
    }
    if msg == WM_DROPFILES {
        let handled = with_launcher(|l| {
            if let Some(dock) = l.dock.as_ref().filter(|dock| dock.shared()) {
                dock.dispatch(msg, wparam, lparam);
                true
            } else {
                false
            }
        });
        if handled != Some(true) {
            unsafe { DragFinish(HDROP(wparam.0 as _)) };
        }
        return LRESULT(0);
    }
    let _trace_timer = (msg == WM_TIMER).then(|| util::perf::Span::new("launcher_wm_timer"));
    if msg == WM_WTSSESSION_CHANGE && wparam.0 == WTS_SESSION_UNLOCK as usize {
        with_launcher_or_requeue(hwnd, msg, wparam, lparam, |l| {
            l.restart_win_key();
        });
        return LRESULT(0);
    }
    if msg == WM_POWERBROADCAST && wparam.0 == PBT_APMRESUMEAUTOMATIC as usize {
        // The theme filter below only passes battery-saver power broadcasts.
        unsafe {
            let _ = PostMessageW(
                Some(hwnd),
                update_notice::MESSAGE,
                WPARAM(update_notice::CATCH_UP),
                LPARAM(0),
            );
        }
        with_launcher_or_requeue(hwnd, msg, wparam, LPARAM(0), |l| {
            l.restart_win_key();
        });
        return LRESULT(1);
    }
    // The brightness payload is valid only during this call, before broadcast filtering or deferral.
    if msg == WM_POWERBROADCAST && wparam.0 == PBT_POWERSETTINGCHANGE as usize && lparam.0 != 0 {
        let setting = lparam.0 as *const POWERBROADCAST_SETTING;
        if unsafe { (&raw const (*setting).PowerSetting).read_unaligned() } == BRIGHTNESS_GUID
            && unsafe { (&raw const (*setting).DataLength).read_unaligned() } >= 4
        {
            let percent = unsafe { (&raw const (*setting).Data).cast::<u32>().read_unaligned() }.min(100);
            commands::brightness::note(percent);
            let _ = unsafe {
                PostMessageW(
                    Some(hwnd),
                    WM_APP_NOW_LEVEL,
                    WPARAM(crate::messages::NOW_BRIGHTNESS),
                    LPARAM(0),
                )
            };
            return LRESULT(1);
        }
    }
    let Some(filtered) = (unsafe { crate::theme::filter_broadcast(msg, wparam, lparam) }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    if filtered != msg {
        return unsafe { wndproc(hwnd, filtered, wparam, LPARAM(0)) };
    }
    // Reload can replace/drop Dock, and quit destroys it. A standalone dock menu
    // borrows State without borrowing Launcher, so delay ownership changes too.
    if matches!(msg, WM_APP_RELOAD | WM_APP_QUIT)
        && LAUNCHER.with(|cell| {
            cell.try_borrow().ok().is_some_and(|launcher| {
                launcher.as_ref().and_then(|l| l.dock.as_ref()).is_some_and(|dock| {
                    dock.defer_owner_message(
                        if msg == WM_APP_RELOAD {
                            "reload_owner"
                        } else {
                            "quit_owner"
                        },
                        msg,
                        wparam,
                        lparam,
                    )
                })
            })
        })
    {
        return LRESULT(0);
    }
    let busy = LAUNCHER.with(|cell| cell.try_borrow_mut().is_err());
    if busy
        && (Dock::owns_message(msg, wparam)
            || dock::retain_message(msg)
            || matches!(
                msg,
                WM_HOTKEY
                    | WM_APP_SHOW
                    | WM_APP_QUIT
                    | WM_APP_RELOAD
                    | WM_APP_INDEX
                    | WM_APP_FILES
                    | WM_PLUGIN_RESULTS
                    | WM_APP_COMMANDS
                    | WM_APP_NOW_LEVEL
                    | WM_APP_PREVIEW
                    | WM_LAUNCHER_BEHIND
                    | WM_APP_FRAME
                    | update_notice::MESSAGE
                    | crate::channel::NATIVE_SETTINGS_MESSAGE
                    | WM_CLOSE
                    | dock::WM_SHOW_NOW
                    | dock::WM_SHOW_LAUNCHER
                    | dock::WM_DOCK_SHOW_TASKBAR
                    | dock::WM_DOCK_RESCAN
                    | WM_DOCK_SPACE_PLACED
                    | taskbar::WM_TASKBAR_SHOW
                    | taskbar::WM_TASKBAR_RESULT
                    | taskbar::WM_RECOVERY_DONE
            )
            || msg == TASKBAR_CREATED.load(Ordering::Relaxed))
    {
        // These handlers never consume the ephemeral broadcast/DPI payload.
        let lp = if matches!(msg, WM_DPICHANGED | WM_SETTINGCHANGE | WM_POWERBROADCAST | WM_INPUT) {
            LPARAM(0)
        } else {
            lparam
        };
        let deferred_msg = if msg == WM_INPUT { dock::WM_DOCK_WAKE } else { msg };
        PENDING_MESSAGES.with(|q| {
            let mut q = q.borrow_mut();
            let lp_key = dock::message_queue_lparam_key(deferred_msg, wparam, lp);
            let key = (deferred_msg, wparam.0, lp_key);
            let value = (hwnd, deferred_msg, wparam, lp);
            if matches!(msg, WM_HOTKEY | WM_DOCK_NUMBER) {
                q.append(key, value);
            } else {
                q.push(key, value);
            }
        });
        // Our WM_CLOSE handler hides Wisp; the default would destroy it.
        if msg == WM_CLOSE {
            return LRESULT(0);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let result = unsafe { wndproc_inner(hwnd, msg, wparam, lparam) };
    if !busy {
        replay_pending_messages();
    }
    result
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // The dock's app menu lands here when the dock shares the launcher's window.
    if DRAGGING.with(Cell::get)
        && matches!(
            msg,
            WM_ACTIVATE
                | WM_HOTKEY
                | WM_APP_SHOW
                | WM_KEYDOWN
                | WM_SYSKEYDOWN
                | WM_CHAR
                | WM_MOUSEMOVE
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_RBUTTONUP
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
        )
    {
        return LRESULT(0);
    }
    let dock_message = with_launcher(|l| {
        l.unified()
            && (Dock::owns_message(msg, wparam)
                || !l.visible
                    && l.morph.is_none()
                    && matches!(
                        msg,
                        WM_PAINT
                            | WM_MOUSEMOVE
                            | WM_MOUSELEAVE
                            | WM_MOUSEACTIVATE
                            | WM_CAPTURECHANGED
                            | WM_LBUTTONDOWN
                            | WM_LBUTTONUP
                            | WM_MBUTTONUP
                            | WM_RBUTTONUP
                            | WM_MOUSEWHEEL
                            | WM_MOUSEHWHEEL
                            | WM_NCACTIVATE
                    ))
    })
    .unwrap_or(false);
    if dock_message {
        return with_launcher(|l| l.dock.as_ref().unwrap().dispatch(msg, wparam, lparam)).unwrap_or(LRESULT(0));
    }
    // A launcher that is a preview's frame has nothing to point at.
    if matches!(
        msg,
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
    ) && with_launcher(|l| {
        let Some(shape) = &l.preview_shape else {
            return false;
        };
        // With Windows set to scroll only the active window, the wheel comes here.
        if let (WM_MOUSEWHEEL | WM_MOUSEHWHEEL, Some(window)) = (msg, &shape.window) {
            window.wheel(msg, wparam, lparam);
        }
        true
    })
    .unwrap_or(false)
    {
        return LRESULT(0);
    }
    match msg {
        // DWM needs the frame styles for acrylic. Make the full window client area.
        WM_NCCALCSIZE if wparam.0 != 0 => return LRESULT(0),
        // Keep the activation state but never paint the caption. It lands on
        // the client area, as a "Wisp" title strip across the top of the dock.
        // This also covers the dock's menus: while one is open the launcher is
        // borrowed, so the dock's own handler above never sees the message.
        WM_NCACTIVATE => return unsafe { DefWindowProcW(hwnd, msg, wparam, LPARAM(-1)) },
        WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
        WM_HOTKEY => {
            if !crate::native_settings::record_hotkey(lparam) {
                let plugin = with_launcher(|l| l.activate_plugin_shortcut(wparam.0 as i32)).unwrap_or(false);
                if !plugin {
                    if wparam.0 as i32 == DOCK_HOTKEY_ID {
                        with_launcher(Launcher::toggle_dock_lock);
                    } else {
                        util::perf::input("hotkey_to_content");
                        with_launcher(Launcher::toggle);
                    }
                }
            }
        }
        WM_DOCK_NUMBER => {
            with_launcher(|l| {
                if l.config.win_number_keys
                    && let Some(dock) = &l.dock
                {
                    dock.dispatch(msg, wparam, lparam);
                }
            });
        }
        crate::channel::NATIVE_SETTINGS_MESSAGE => {
            if let Err(error) = crate::native_settings::open(wparam.0) {
                tray::notify(hwnd, "Could not open native Settings", &error.message(), true);
            }
        }
        WM_APP_SHOW => {
            with_launcher(Launcher::show);
        }
        WM_TIMER if capture::owns_timer(wparam.0) => capture::on_timer(hwnd, wparam.0),
        WM_TIMER if wparam.0 == crate::whats_new_seen::TIMER => crate::whats_new_seen::tick(hwnd),
        WM_APP_QUIT => unsafe {
            crate::native_settings::close();
            let _ = DestroyWindow(hwnd);
        },
        WM_APP_RELOAD => {
            with_launcher(|l| {
                l.reload_config_if_changed();
                // Providers first, so a refresh below asks the current ones.
                if let Some(dock) = &mut l.dock {
                    if wparam.0 == crate::settings_system::PLUGIN_PACKAGES_CHANGED {
                        dock.configure(&dock::DockConfig::from(&l.config));
                    }
                    dock.reload_pins();
                }
                l.sync_launcher_plugins();
                l.read_update_notice();
            });
        }
        update_notice::MESSAGE => {
            with_launcher(|l| match wparam.0 {
                update_notice::CHECK_DONE => {
                    if l.updates.complete(hwnd) {
                        l.read_update_notice();
                        crate::native_settings::post_update_notice();
                    }
                }
                update_notice::CATCH_UP => l.updates.catch_up(hwnd),
                update_notice::CHECK_NOW if lparam.0 == update_notice::INSTALLER_REQUEST => {
                    l.updates.start_from_installer(hwnd);
                }
                update_notice::CHECK_NOW => l.updates.start(hwnd, true),
                _ => {}
            });
        }
        WM_TIMER if wparam.0 == update_notice::TIMER => {
            with_launcher(|l| l.updates.start(hwnd, false));
        }
        WM_APP_FRAME => {
            crate::flicker_log::frame();
            PACER.with(|pacer| {
                if let Some(pacer) = pacer.borrow().as_ref() {
                    pacer.pending.store(false, Ordering::Release);
                }
            });
            with_launcher(|l| {
                // Ended moves go first, so the frame that follows draws them at rest.
                let now = Instant::now();
                let mut moving = l.highlight.is_some() || l.rows_shift.is_some() || l.arrival.is_some();
                l.highlight = l.highlight.filter(|glide| !glide.done(now));
                l.rows_shift = l.rows_shift.filter(|glide| !glide.done(now));
                l.arrival = l.arrival.filter(|fade| !fade.done(now));
                if let Some(open) = &mut l.surface
                    && open.slides.iter().any(Option::is_some)
                {
                    open.slides = open.slides.map(|slide| slide.filter(|slide| !slide.done(now)));
                    moving = true;
                }
                moving |= l.step_glass();
                // A morph's frame draws them too: one paint a frame.
                if !l.step_morph() && moving {
                    l.invalidate();
                }
                if let Some(dock) = &mut l.dock {
                    dock.frame();
                }
                l.step_preview();
            });
            // Also inside a modal loop, where the main loop doesn't run.
            sync_frames();
        }
        WM_APP_PREVIEW => with_launcher_or_requeue(hwnd, msg, wparam, lparam, |l| l.on_preview(wparam.0)),
        WM_LAUNCHER_BEHIND => with_launcher_or_requeue(hwnd, msg, wparam, lparam, Launcher::take_behind),
        WM_TIMER if wparam.0 == PREVIEW_TIMER => {
            with_launcher(|l| l.on_preview(preview::host::WAITED));
        }
        WM_APP_INDEX => with_launcher_or_requeue(hwnd, msg, wparam, lparam, Launcher::drain_index_events),
        WM_APP_FILES => with_launcher_or_requeue(hwnd, msg, wparam, lparam, Launcher::drain_file_results),
        WM_PLUGIN_RESULTS => with_launcher_or_requeue(hwnd, msg, wparam, lparam, Launcher::drain_plugin_launcher),
        WM_TIMER if wparam.0 == PLUGIN_QUERY_TIMER => {
            with_launcher(Launcher::plugin_query_stable);
        }
        WM_TIMER if wparam.0 == PLUGIN_OPEN_TIMER => {
            with_launcher(Launcher::expire_plugin_open);
        }
        WM_APP_COMMANDS => with_launcher_or_requeue(hwnd, msg, wparam, lparam, Launcher::drain_command_events),
        WM_APP_NOW_LEVEL => {
            with_launcher(|l| match wparam.0 {
                crate::messages::NOW_OUTPUT => l.commands.refresh(),
                crate::messages::NOW_BRIGHTNESS => {
                    let shown = commands::brightness::shown();
                    if l.accepts_slider(Slot::Brightness) && shown.is_some() && shown != l.command_state.brightness {
                        l.command_state.brightness = shown;
                        l.update_surface();
                    }
                }
                _ => {
                    if l.accepts_slider(Slot::Volume) && commands::audio::update_level(&mut l.command_state.audio) {
                        l.update_surface();
                    }
                }
            });
        }
        WM_ACTIVATE if loword(wparam.0) == WA_INACTIVE => {
            with_launcher_or_requeue(hwnd, msg, wparam, lparam, Launcher::focus_lost)
        }
        WM_TIMER if wparam.0 == WIN_KEY_TIMER => {
            with_launcher(|l| {
                l.try_win_key();
            });
        }
        WM_TIMER if wparam.0 == FOCUS_TIMER => {
            with_launcher(Launcher::watch_focus);
        }
        WM_DPICHANGED => {
            with_launcher(|l| {
                if let Some(dock) = &l.dock {
                    dock.dispatch(msg, wparam, lparam);
                }
                l.on_dpi_changed(loword(wparam.0));
            });
            return LRESULT(0);
        }
        // The closed launcher's window is the dock's, and a menu can leave it
        // in front. Keys typed then must not edit a launcher no one sees.
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_CHAR if with_launcher(|l| !l.visible) == Some(true) => {}
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            // Holding Enter must not toggle a radio again after its worker finishes.
            if wparam.0 == VK_RETURN.0 as usize
                && lparam.0 & (1 << 30) != 0
                && with_launcher(|l| l.radios.wifi.is_some()) == Some(true)
            {
                return LRESULT(0);
            }
            if with_launcher(|l| l.on_key(VIRTUAL_KEY(wparam.0 as u16), lparam.0 & (1 << 30) != 0)) == Some(true) {
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            util::perf::input("key_to_content");
            with_launcher(|l| l.on_char(wparam.0 as u16));
            return LRESULT(0);
        }
        // Suppress the Windows beep for Alt shortcuts handled by the launcher.
        WM_SYSCHAR => return LRESULT(0),
        WM_RBUTTONUP => {
            let (_, y) = mouse_pos(lparam);
            with_launcher(|l| {
                if l.visible
                    && l.surface.is_none()
                    && l.morph.is_none()
                    && let Some(row) = l.row_at(y)
                    && row < l.results.len()
                {
                    l.move_selection(row as isize - l.selected as isize, false);
                    l.enter_scope();
                    l.invalidate();
                }
            });
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let point = mouse_pos(lparam);
            with_launcher(|l| {
                l.drag_consumed = false;
                l.slider_drag = None;
                if l.visible && l.surface.is_some() && l.morph.is_none() {
                    let (x, y) = l.content_point(point.0, point.1);
                    if l.press_slider(x, y) {
                        l.result_press = None;
                        unsafe {
                            SetCapture(hwnd);
                        }
                        return;
                    }
                }
                l.result_press = if l.visible && l.surface.is_none() {
                    let (_, y) = l.content_point(point.0, point.1);
                    l.row_at(y).and_then(|row| l.results.get(row)).map(|item| ResultPress {
                        point,
                        item: item.clone(),
                        waiting_query: l.waiting_keyword_query(),
                        drag: if l.morph.is_none() {
                            Payload::from_result(item)
                        } else {
                            None
                        },
                    })
                } else {
                    None
                };
                if l.result_press.is_some() {
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
            });
        }
        WM_CAPTURECHANGED => {
            with_launcher(|l| {
                l.result_press = None;
                l.slider_drag = None;
            });
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_pos(lparam);
            let payload = with_launcher(|l| {
                if l.slider_drag.is_some() {
                    if wparam.0 & 1 == 0 {
                        // The button-up went elsewhere.
                        l.slider_drag = None;
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    } else {
                        let (x, _) = l.content_point(x, y);
                        l.drag_slider(x);
                        return None;
                    }
                }
                if wparam.0 & 1 == 0 {
                    if l.result_press.take().is_some() {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                } else if let Some(press) = l.result_press.as_mut().filter(|press| press.drag.is_some()) {
                    let size = unsafe {
                        (
                            GetSystemMetricsForDpi(SM_CXDRAG, l.dpi),
                            GetSystemMetricsForDpi(SM_CYDRAG, l.dpi),
                        )
                    };
                    if drag::crossed_threshold(press.point, (x, y), size) {
                        l.drag_consumed = true;
                        return press.drag.take();
                    }
                }
                let (x, y) = l.content_point(x, y);
                l.on_mouse_move(x, y);
                None
            })
            .flatten();
            if let Some(payload) = payload {
                run_drag(hwnd, payload);
                return LRESULT(0);
            }
        }
        WM_LBUTTONUP => {
            let (x, y) = mouse_pos(lparam);
            with_launcher(|l| {
                if l.slider_drag.is_some() {
                    let (x, _) = l.content_point(x, y);
                    l.drag_slider(x);
                    l.slider_drag = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return;
                }
                let consumed = std::mem::take(&mut l.drag_consumed);
                let pressed = l.result_press.take();
                let captured = pressed.is_some();
                if captured {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                let mut rect = RECT::default();
                let inside = !captured
                    || unsafe { GetClientRect(hwnd, &mut rect).is_ok() && PtInRect(&rect, POINT { x, y }).as_bool() };
                if !consumed && inside {
                    let (x, y) = l.content_point(x, y);
                    l.on_click(x, y, pressed.as_ref());
                }
            });
        }
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as u16 as i16;
            with_launcher(|l| l.on_wheel(delta.into()));
        }
        WM_TIMER if wparam.0 == SURFACE_TIMER => {
            with_launcher(Launcher::surface_tick);
        }
        WM_TIMER if wparam.0 == CARET_TIMER => {
            with_launcher(|l| {
                l.caret_visible = !l.caret_visible;
                l.invalidate();
            });
        }
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            with_launcher(Launcher::paint);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        },
        WM_ERASEBKGND => return LRESULT(1),
        // Battery saver and theme changes can turn transparency off.
        WM_THEMECHANGED | WM_POWERBROADCAST => {
            with_launcher(|l| {
                l.apply_theme();
                l.sync_motion();
                if let Some(dock) = &l.dock {
                    dock.on_broadcast(msg, wparam, l.morph.is_some());
                }
                if msg == WM_POWERBROADCAST {
                    l.commands.refresh();
                }
            });
        }
        WM_SETTINGCHANGE => {
            // Explorer waits for every window while it broadcasts this, and
            // the taskbar hider asks Explorer for its state: let it go first.
            unsafe {
                let _ = ReplyMessage(LRESULT(0));
            }
            with_launcher(|l| {
                l.sync_motion();
                if let Some(dock) = &l.dock {
                    dock.on_broadcast(msg, wparam, l.morph.is_some());
                }
                // Other settings that get this far are the dock's alone.
                if wparam.0 == SPI_SETWORKAREA.0 as usize {
                    l.on_taskbar_message(msg);
                }
            });
        }
        WM_DISPLAYCHANGE | taskbar::WM_TASKBAR_SHOW | taskbar::WM_RECOVERY_DONE => {
            if msg == WM_DISPLAYCHANGE {
                with_launcher(|l| {
                    if let Some(dock) = &l.dock {
                        dock.dispatch(msg, wparam, lparam);
                    }
                });
            }
            unsafe {
                let _ = ReplyMessage(LRESULT(0));
            }
            with_launcher(|l| {
                l.on_taskbar_message(msg);
                if msg == WM_DISPLAYCHANGE {
                    l.restart_win_key();
                    if !l.visible
                        && let Some(dock) = &mut l.dock
                    {
                        dock.refresh();
                    }
                }
            });
        }
        dock::WM_SHOW_NOW => {
            with_launcher(|l| {
                l.load_surfaces();
                if l.surface_named("Now").is_some() {
                    l.show();
                    if let Some(index) = l.surface_named("Now") {
                        l.open_surface(index);
                    }
                } else if let Err(error) = crate::launch::open("ms-actioncenter:") {
                    eprintln!("Dock Now: {error}");
                }
            });
        }
        dock::WM_SHOW_LAUNCHER => {
            with_launcher(|l| {
                l.show();
                if wparam.0 == 1
                    && let Some(id) = crate::plugins::take_launcher_request()
                {
                    l.type_keyword(id);
                }
            });
        }
        dock::WM_DOCK_SHOW_TASKBAR => {
            with_launcher(Launcher::peek_taskbar);
        }
        dock::WM_DOCK_RESCAN => {
            with_launcher(|l| {
                l.indexer.rescan_for_new_app();
                l.last_scan = Instant::now();
            });
        }
        WM_DOCK_SPACE_PLACED => {
            with_launcher(|l| l.dock_space_placed(wparam));
        }
        taskbar::WM_TASKBAR_RESULT => {
            with_launcher(Launcher::drain_taskbar_results);
        }
        WM_TIMER if wparam.0 == PEEK_TIMER => {
            with_launcher(Launcher::peek_tick);
        }
        WM_TIMER if wparam.0 == TASKBAR_TIMER => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TASKBAR_TIMER);
            }
            with_launcher(Launcher::sync_taskbar);
        }
        WM_ENDSESSION if wparam.0 != 0 => taskbar::emergency_restore(),
        tray::WM_TRAY => {
            let event = loword(lparam.0 as usize);
            match tray::notification_click(event) {
                tray::Click::Update => {
                    let _ = launch::update_settings();
                }
                tray::Click::Plugin {
                    plugin,
                    generation,
                    action,
                } => {
                    with_launcher(|l| l.plugin_notification_activate(plugin, generation, action));
                }
                tray::Click::None => match event {
                    WM_LBUTTONUP => {
                        with_launcher(Launcher::show);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        // Release the launcher borrow before the menu's modal loop handles messages.
                        let Some(hotkey) = with_launcher(|l| l.registered_hotkey.clone().unwrap_or_default()) else {
                            return LRESULT(0);
                        };
                        let cmd = tray::show_menu(hwnd, &hotkey, system::autostart_enabled());
                        with_launcher(|l| l.on_tray_command(cmd));
                    }
                    _ => {}
                },
            }
        }
        // Keep Wisp running after Alt+F4 so the shortcut can reopen the launcher.
        WM_CLOSE => {
            with_launcher(Launcher::hide);
            return LRESULT(0);
        }
        WM_DESTROY => unsafe {
            with_launcher(Launcher::shutdown);
            PostQuitMessage(0);
        },
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            // Explorer removes tray icons when it restarts.
            with_launcher(|l| {
                tray::add(l.hwnd, l.tray_icon, &l.tooltip());
                l.updates.notify(l.hwnd);
                // The new Explorer shows its taskbar again.
                l.on_taskbar_message(m);
                // Our tray host broadcasts the same message on refreshes, so
                // restart the hook only for a new Explorer tray.
                let explorer = crate::tray_host::explorer_tray();
                if explorer.is_some() && explorer != l.explorer_tray {
                    l.restart_win_key();
                }
            });
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Puts early plugin rows after the built-in matches, before the web search,
/// and late ones at the bottom.
fn merge_plugin_rows(results: &mut Vec<ResultItem>, early: Vec<ResultItem>, late: Vec<ResultItem>) {
    let web = results
        .iter()
        .position(|result| result.kind == Kind::Web)
        .unwrap_or(results.len());
    results.splice(web..web, early);
    results.extend(late);
}

/// A bounded query for the wire, cut on a character boundary.
fn plugin_text(text: &str) -> Option<wisp_plugin_api::QueryText> {
    if text.is_empty() {
        return None;
    }
    let mut end = text.len().min(wisp_plugin_api::MAX_QUERY);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    wisp_plugin_api::QueryText::new(&text[..end]).ok()
}

fn duplicates_app(file: &ResultItem, base: &[ResultItem]) -> bool {
    file.path().is_some_and(|path| {
        base.iter().any(|app| {
            app.kind == Kind::App
                && app
                    .path()
                    .is_some_and(|other| other == path || other.to_lowercase() == path.to_lowercase())
        })
    })
}

fn same_result(left: &ResultItem, right: &ResultItem) -> bool {
    left.kind == right.kind && left.action == right.action && (left.action != Action::None || left.title == right.title)
}

fn result_selection(results: &[ResultItem], anchor: Option<&ResultItem>, old: usize) -> usize {
    let Some(anchor) = anchor else { return 0 };
    results
        .iter()
        .position(|item| same_result(item, anchor) && item.title == anchor.title)
        .or_else(|| results.iter().position(|item| same_result(item, anchor)))
        .unwrap_or_else(|| old.min(results.len().saturating_sub(1)))
}

/// Groups results by section, keeping their order within each section. The
/// sections follow their best matches, so the best result stays first.
fn group_by_section(results: &mut [ResultItem]) {
    let mut first = [usize::MAX; 9];
    for (index, result) in results.iter().enumerate() {
        let section = &mut first[result.kind.section() as usize];
        *section = (*section).min(index);
    }
    results.sort_by_key(|result| first[result.kind.section() as usize]);
}

#[cfg(test)]
mod tests {
    use super::{
        Duration, FileQuery, Instant, Slide, Wheel, bang_beats_window_prefix, duplicates_app, fit_rows,
        group_by_section, merge_plugin_rows, mouse_moved, outside_updates, plugin_early, plugin_text, result_selection,
        same_result, side_launcher_rect,
    };
    use crate::dock::logic::Edge;
    use crate::render::layout;
    use crate::search::{Action, Kind, ResultItem};
    use windows::Win32::Foundation::RECT;

    #[test]
    fn no_two_features_share_a_timer() {
        use super::*;
        // They run on one window: the first to claim an id takes every tick.
        let mut ids = [
            CARET_TIMER,
            SURFACE_TIMER,
            PEEK_TIMER,
            TASKBAR_TIMER,
            update_notice::TIMER,
            PREVIEW_TIMER,
            FOCUS_TIMER,
            PLUGIN_QUERY_TIMER,
            PLUGIN_OPEN_TIMER,
            crate::whats_new_seen::TIMER,
        ];
        ids.sort_unstable();
        assert!(ids.windows(2).all(|pair| pair[0] != pair[1]), "{ids:?}");
        for id in ids {
            assert!(!Dock::owns_message(WM_TIMER, WPARAM(id)), "{id}");
        }
    }

    #[test]
    fn a_bang_beats_the_window_prefix() {
        assert!(bang_beats_window_prefix("w !yt cats", &[]));
        assert_eq!(crate::commands::without_window_prefix("  W !yt cats"), "!yt cats");
        assert!(bang_beats_window_prefix("W cats !yt", &[]));
        // Without a known bang, `w ` lists windows; without `w `, nothing to beat.
        assert!(!bang_beats_window_prefix("w code", &[]));
        assert!(!bang_beats_window_prefix("w !nosuchbang", &[]));
        assert!(!bang_beats_window_prefix("!yt w", &[]));
    }

    #[test]
    fn a_file_search_distinguishes_a_retyped_query_and_a_changed_limit() {
        let old = FileQuery {
            id: 1,
            text: "readme".into(),
            limit: 5,
        };
        let current = FileQuery {
            id: 3,
            text: old.text.clone(),
            limit: 5,
        };
        assert!(old.matches("readme", 5));
        assert!(current.matches("readme", 5));
        assert!(!current.matches("readme", 30));
        assert!(!current.accepts(old.id));
        assert!(current.accepts(3));
    }

    #[test]
    fn late_results_keep_an_explicit_selection_even_when_it_was_first() {
        let web = ResultItem::new(Kind::Web, "Search web", "", Action::Open("https://example.test".into()));
        let file = ResultItem::new(Kind::File, "Report", "", Action::Open(r"C:\report.txt".into()));
        let results = [file, web.clone()];
        assert_eq!(result_selection(&results, None, 0), 0);
        assert_eq!(result_selection(&results, Some(&web), 0), 1);
        assert_eq!(result_selection(&[], Some(&web), 1), 0);
    }

    #[test]
    fn a_mouse_release_cannot_activate_a_replacement_row() {
        let file = |path: &str| ResultItem::new(Kind::File, "Report", "", Action::Open(path.into()));
        let pressed = file(r"C:\projects\report.txt");
        assert!(!same_result(&file(r"C:\downloads\report.txt"), &pressed));
        assert!(same_result(&file(r"C:\projects\report.txt"), &pressed));
    }

    #[test]
    fn mixed_results_hide_only_files_already_shown_as_apps() {
        let app = ResultItem::new(
            Kind::App,
            "Editor",
            "",
            Action::Launch {
                id: "editor".into(),
                path: Some(r"C:\Tools\Editor.exe".into()),
                admin: false,
            },
        );
        let file = |path: &str| ResultItem::new(Kind::File, "Editor", "", Action::Open(path.into()));
        let editor = file(r"c:\tools\editor.exe");
        assert!(!duplicates_app(&editor, &[]));
        assert!(duplicates_app(&editor, std::slice::from_ref(&app)));
        assert!(!duplicates_app(&file(r"C:\Downloads\Editor.exe"), &[app]));
    }

    #[test]
    fn search_results_keep_the_opening_fade_on_schedule() {
        let dock = RECT::default();
        let short = RECT { top: -80, ..dock };
        let tall = RECT { top: -300, ..dock };
        let mut morph = super::Morph::new(dock, short, true, 0.25, Default::default());
        morph.opacity = 0.625;
        let start = morph.start;
        morph.retarget(Some(short), tall);
        // The fade goes on as it was, and the size from where it had got to.
        assert_eq!(morph.start, start);
        assert_eq!(morph.path.from, short);
        assert!(morph.left >= start);
        assert_eq!(morph.path.to, tall);
        assert_eq!(morph.opacity(), 0.625);
        assert_eq!(morph.opacity_at(crate::morph::duration(true)), 1.0);
    }

    #[test]
    fn search_resize_continues_from_the_displayed_frame() {
        let short = RECT {
            left: 10,
            top: 700,
            right: 610,
            bottom: 800,
        };
        let tall = RECT { top: 300, ..short };
        let mut morph = super::Morph::new(short, tall, true, 1.0, Default::default());
        for target in [short, tall] {
            let frame = morph.path.at(60.0, true);
            morph.retarget(Some(frame), target);
            assert_eq!(morph.path.at(0.0, true), frame);
            assert_eq!(morph.path.at(20.0, true).bottom, 800);
            assert_eq!(morph.path.to, target);
            assert_eq!(morph.opacity(), 1.0);
            let left = morph.left;
            morph.retarget(Some(frame), target);
            assert_eq!(morph.left, left);
        }
    }

    #[test]
    fn slide_eases_and_retargets_from_its_current_position() {
        let start = Instant::now();
        let slide = Slide::retarget(None, 20, 100, start);
        assert_eq!(slide.position(start), 20.0);
        assert_eq!(slide.position(start + crate::motion::QUICK), 100.0);
        let halfway = start + crate::motion::QUICK / 2;
        let shown = slide.position(halfway);
        assert!(shown > 20.0 && shown < 100.0);
        let next = Slide::retarget(Some(slide), 100, 40, halfway);
        assert_eq!(next.position(halfway), shown);
        assert_eq!(next.position(halfway + crate::motion::QUICK), 40.0);
    }

    #[test]
    fn a_mouse_wheel_steps_once_a_notch() {
        let mut wheel = Wheel::default();
        assert_eq!(wheel.steps(120, 1), 1);
        assert_eq!(wheel.steps(-120, 1), -1);
        // A fast wheel reports several notches in one message.
        assert_eq!(wheel.steps(360, 1), 3);
        assert_eq!(wheel.steps(-240, 1), -2);
        assert_eq!(wheel.rest, 0);
    }

    #[test]
    fn touchpad_deltas_add_up_to_a_step() {
        let mut wheel = Wheel::default();
        // Four small deltas make one notch, not four steps.
        assert_eq!([30, 30, 30, 30].map(|delta| wheel.steps(delta, 1)), [0, 0, 0, 1]);
        // What is left over counts toward the next step.
        assert_eq!([100, 100, 100].map(|delta| wheel.steps(delta, 1)), [0, 1, 1]);
        assert_eq!(wheel.steps(60, 1), 1);
        assert_eq!([-50, -50, -50].map(|delta| wheel.steps(delta, 1)), [0, 0, -1]);
    }

    #[test]
    fn turning_the_wheel_back_drops_the_leftover() {
        let mut wheel = Wheel::default();
        assert_eq!(wheel.steps(100, 1), 0);
        // Not 70 toward the old direction: the turn starts from here.
        assert_eq!(wheel.steps(-30, 1), 0);
        assert_eq!(wheel.steps(-90, 1), -1);
        assert_eq!(wheel.steps(119, 1), 0);
        assert_eq!(wheel.steps(1, 1), 1);
    }

    #[test]
    fn finer_steps_lose_nothing_of_a_notch() {
        // 48 or 60 pixels a notch, whatever the deltas it arrives in.
        for per_notch in [48, 60, 72] {
            for delta in [1, 7, 15, 40, 120] {
                let mut wheel = Wheel::default();
                let down: i32 = (0..120).map(|_| wheel.steps(-delta, per_notch)).sum();
                assert_eq!(down, -delta * per_notch, "{per_notch} {delta}");
                assert_eq!(wheel.rest, 0);
                let up: i32 = (0..120).map(|_| wheel.steps(delta, per_notch)).sum();
                assert_eq!(up, delta * per_notch);
            }
        }
        let mut wheel = Wheel::default();
        // A delta of 3 is 1.2 pixels at 48 a notch: one now, the rest later.
        assert_eq!([3, 3, 3, 3, 3].map(|delta| wheel.steps(delta, 48)), [1, 1, 1, 1, 2]);
    }

    #[test]
    fn outside_updates_wait_for_commands_and_dragging() {
        assert!(outside_updates(2, 2, false));
        assert!(!outside_updates(1, 2, false));
        assert!(!outside_updates(2, 2, true));
    }

    #[test]
    fn results_group_by_section_in_the_order_of_their_best_match() {
        let item = |kind, title: &str| ResultItem::new(kind, title, "", Action::Copy(String::new()));
        let mut results = vec![
            item(Kind::Command, "wifi"),
            item(Kind::App, "app 1"),
            item(Kind::File, "file 1"),
            item(Kind::Command, "time"),
            item(Kind::Folder, "folder"),
            item(Kind::App, "app 2"),
            item(Kind::Web, "web"),
        ];
        group_by_section(&mut results);
        let titles: Vec<_> = results.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["wifi", "time", "app 1", "app 2", "file 1", "folder", "web"]);
    }

    #[test]
    fn side_results_hit_their_bottom_aligned_painted_rows() {
        let sections = [0];
        let column_height = 500.0;
        let row_top = layout::row_top(0, &sections, column_height, true);
        assert_eq!(
            layout::row_at(row_top + layout::ROW_H / 2.0, &sections, column_height, true),
            Some(0)
        );
        assert_eq!(layout::row_at(10.0, &sections, column_height, true), None);
    }

    #[test]
    fn stationary_cursor_keeps_selection_across_layout_changes() {
        let mut last = Some((800, 600));
        // Growing or moving the launcher changes content coordinates, not these.
        for _ in 0..3 {
            assert!(!mouse_moved(&mut last, (800, 600)));
        }
    }

    #[test]
    fn real_cursor_movement_allows_hover() {
        let mut last = Some((-800, 600));
        assert!(mouse_moved(&mut last, (-799, 600)));
        assert!(!mouse_moved(&mut last, (-799, 600)));
        assert!(mouse_moved(&mut last, (-799, 601)));
        assert!(mouse_moved(&mut last, (-800, 600)));
    }

    #[test]
    fn unknown_cursor_position_needs_a_baseline() {
        let mut last = None;
        assert!(!mouse_moved(&mut last, (800, 600)));
        assert_eq!(last, Some((800, 600)));
        assert!(mouse_moved(&mut last, (801, 600)));
    }

    #[test]
    fn side_launcher_sits_beside_the_dock_centered_down_the_side() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            side_launcher_rect(Edge::Left, work, 12, 680, 400),
            RECT {
                left: 12,
                top: 340,
                right: 692,
                bottom: 740
            }
        );
        assert_eq!(
            side_launcher_rect(Edge::Right, work, 12, 680, 400),
            RECT {
                left: 1228,
                top: 340,
                right: 1908,
                bottom: 740
            }
        );
        // Taller than the screen: clamped inside the margins.
        let tall = side_launcher_rect(Edge::Left, work, 12, 680, 2000);
        assert_eq!((tall.top, tall.bottom), (12, 1068));
    }

    #[test]
    fn fit_rows_always_keeps_one_row() {
        assert_eq!(fit_rows(0.0), 1);
        assert!(fit_rows(1000.0) > fit_rows(500.0));
    }

    fn row(kind: Kind, title: &str) -> ResultItem {
        ResultItem::new(kind, title, "", Action::None)
    }

    #[test]
    fn plugin_rows_join_early_and_stay_late() {
        let app = row(Kind::App, "Notepad");
        let web = row(Kind::Web, "Search");
        let early = row(Kind::Plugin, "Early");
        let late = row(Kind::Plugin, "Late");
        let mut results = vec![app, web];
        merge_plugin_rows(&mut results, vec![early], vec![late]);
        let titles: Vec<_> = results.iter().map(|result| result.title.as_str()).collect();
        assert_eq!(titles, ["Notepad", "Early", "Search", "Late"]);
    }

    #[test]
    fn plugin_rows_past_the_deadline_are_late() {
        let started = Instant::now();
        assert!(plugin_early(started, started + Duration::from_millis(100)));
        assert!(!plugin_early(started, started + Duration::from_millis(101)));
    }

    #[test]
    fn late_plugin_results_keep_the_selected_row() {
        let first = row(Kind::App, "Notepad");
        let selected = row(Kind::Web, "Search");
        let mut results = vec![first, selected.clone()];
        let anchor = results.get(1).cloned();
        merge_plugin_rows(&mut results, Vec::new(), vec![row(Kind::Plugin, "Late")]);
        assert_eq!(result_selection(&results, anchor.as_ref(), 1), 1);
        assert_eq!(results[1].title, selected.title);
    }

    #[test]
    fn normal_plugin_queries_stay_bounded() {
        let long = "\u{e9}".repeat(200);
        let text = plugin_text(&long).unwrap();
        assert!(text.as_str().len() <= 256);
        assert!(text.as_str().chars().all(|c| c == '\u{e9}'));
        assert!(plugin_text("").is_none());
    }
}

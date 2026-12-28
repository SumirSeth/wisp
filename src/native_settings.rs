//! Native Settings. Update workers post completions without borrowing UI state.
#[path = "native_settings/controls.rs"]
mod controls;
#[path = "native_settings/moves.rs"]
mod moves;
#[path = "native_settings/pages.rs"]
mod pages;
#[path = "native_settings/plugin_store.rs"]
mod plugin_store;
#[path = "native_settings/plugins_page.rs"]
mod plugins_page;
#[cfg(debug_assertions)]
#[path = "native_settings/shot.rs"]
mod shot;
#[path = "native_settings/tooltip.rs"]
mod tooltip;
#[path = "native_settings/visuals.rs"]
mod visuals;
use crate::{
    config::{Backdrop, Config, Position, Theme},
    editor::Editor,
    plugins::{self, Id as PluginId, InstalledPackage, Status as PluginStatus, settings as plugin_settings},
    settings_config::Store,
    settings_system as system,
};
use controls::{Control, Kind};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use visuals::whats_new;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::Common::*, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows::core::{PCWSTR, Result};

thread_local! {
    static WINDOW: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static HANDLE: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static PENDING_PAGE: Cell<Option<usize>> = const { Cell::new(None) };
}
const UPDATE_DONE: u32 = WM_APP + 31;
const BACKGROUND_UPDATE: usize = 1;
/// Saves the dock color a moment after the last change to it.
const COLOR_TIMER: usize = 42;
/// Saves a slider's value a moment after the last change to it.
const SLIDER_TIMER: usize = 43;
/// Long enough that a drag or a held arrow key saves once it pauses, and
/// short enough that the dock follows a slow drag.
const SLIDER_SAVE_DELAY_MS: u32 = 150;
/// Stands in for a saved plugin secret; typing replaces it.
const MASKED: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

pub fn post_update_notice() {
    HANDLE.with(|handle| {
        let hwnd = handle.get();
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), UPDATE_DONE, WPARAM(BACKGROUND_UPDATE), LPARAM(0));
            }
        }
    });
}

#[derive(Default)]
enum Updates {
    #[default]
    Idle,
    Checking,
    Latest,
    Available(crate::update::Release),
    Installing,
    Failed(String),
}
enum UpdateEvent {
    Checked(std::result::Result<Option<crate::update::Release>, String>),
    Installed(std::result::Result<(), String>),
}
// These numeric IDs also travel in the launcher's Settings window message.
pub(crate) const GENERAL: usize = 0;
const APPEARANCE: usize = 1;
const LAUNCHER: usize = 2;
const ABOUT: usize = 3;
const WELCOME: usize = 4;
const DOCK: usize = 5;
pub(crate) const PLUGINS: usize = 6;
const WHATS_NEW: usize = 7;
const PAGES: [(usize, &str); 6] = [
    (GENERAL, "general"),
    (DOCK, "dock"),
    (LAUNCHER, "launcher"),
    (APPEARANCE, "appearance"),
    (PLUGINS, "plugins"),
    (ABOUT, "about"),
];
const SIDEBAR_COUNT: usize = PAGES.len() + 1;

fn settings_page(id: usize) -> usize {
    if PAGES.iter().any(|&(page, _)| page == id) {
        id
    } else {
        GENERAL
    }
}

pub fn page_arg(args: &[String]) -> usize {
    if args.iter().any(|a| a == "--welcome") {
        return WELCOME;
    }
    if args.iter().any(|a| a == "--whats-new") {
        return WHATS_NEW;
    }
    args.iter()
        .position(|a| a == "--page")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| {
            let name = if s.eq_ignore_ascii_case("search") {
                "launcher"
            } else {
                s
            };
            PAGES
                .iter()
                .find(|&&(_, p)| p.eq_ignore_ascii_case(name))
                .map(|&(id, _)| id)
        })
        .unwrap_or(GENERAL)
}
struct Settings {
    hwnd: HWND,
    renderer: crate::render::Renderer,
    store: Store,
    config: Config,
    plugin_store: plugin_store::PluginStore,
    plugins_page: plugins_page::PluginsPage,
    installed_plugins: Option<BTreeMap<String, InstalledPackage>>,
    plugin_failures: BTreeMap<PluginId, PluginStatus>,
    expanded_plugin_settings: std::collections::BTreeSet<PluginId>,
    controls: Vec<Control>,
    catalog: [Vec<Control>; PAGES.len()],
    sidebar: Vec<Control>,
    messages: Vec<Control>,
    filter: Editor,
    store_query: Editor,
    focus: Option<usize>,
    scroll: f32,
    extent: f32,
    page: usize,
    editor: Editor,
    recording: Option<String>,
    dragging: Option<String>,
    error: Option<String>,
    autostart: bool,
    conflict: bool,
    preview: bool,
    preview_dpi: Option<u32>,
    width: f32,
    height: f32,
    folder: String,
    picker: bool,
    /// Custom was chosen as the search engine, whatever the saved URL is.
    custom_search: bool,
    color: String,
    pending_color: Option<String>,
    /// A slider's id and the value it shows, not yet saved.
    pending_slider: Option<(String, i64)>,
    welcome: Option<usize>,
    tour: Option<whats_new::Tour>,
    hover: Option<usize>,
    tooltip: tooltip::Tooltip,
    /// The focus ring shows only after Tab, never after a click.
    focus_visible: bool,
    pressed: Option<usize>,
    updates: Updates,
    update_notice: crate::update_notice::State,
    update_rx: Option<std::sync::mpsc::Receiver<UpdateEvent>>,
    visuals: visuals::Resources,
    moves: moves::Moves,
}
/// A registered chord is delivered to the launcher even while Settings records.
pub fn record_hotkey(lp: LPARAM) -> bool {
    WINDOW.with(|w| {
        let Ok(mut w) = w.try_borrow_mut() else { return false };
        let Some(s) = w.as_mut().filter(|s| s.recording.is_some()) else {
            return false;
        };
        s.key(((lp.0 as u32) >> 16) as u16);
        unsafe {
            let _ = InvalidateRect(Some(s.hwnd), None, false);
        }
        true
    })
}
/// Closes Settings as the person would, saving what is pending. Left open
/// until the process ends, its window takes seconds to tear down.
pub fn close() {
    let hwnd = HANDLE.with(|h| h.get());
    if !hwnd.is_invalid() {
        unsafe {
            let _ = SendMessageW(hwnd, WM_CLOSE, None, None);
        }
    }
}
pub fn open(page: usize) -> Result<()> {
    open_path(page, crate::config::Config::path(), None, false, None).map(|_| ())
}
pub(crate) fn is_open() -> bool {
    HANDLE.with(|handle| !handle.get().is_invalid())
}

pub(crate) fn open_startup_tour(release: &'static crate::whats_new_seen::Release) -> Result<bool> {
    open_path(WHATS_NEW, Config::path(), None, false, Some(release))
}

fn open_path(
    page: usize,
    path: PathBuf,
    preview_dpi: Option<u32>,
    preview: bool,
    startup: Option<&'static crate::whats_new_seen::Release>,
) -> Result<bool> {
    let existing = HANDLE.with(|h| {
        let hwnd = h.get();
        (!hwnd.is_invalid()).then_some(hwnd)
    });
    if let Some(hwnd) = existing {
        if startup.is_some() {
            return Ok(false);
        }
        PENDING_PAGE.with(|p| p.set(Some(page)));
        WINDOW.with(|w| {
            if let Ok(mut w) = w.try_borrow_mut()
                && let Some(s) = w.as_mut()
            {
                PENDING_PAGE.with(Cell::take);
                s.show_page(page);
                s.load_available_release();
            }
        });
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return Ok(true);
    }
    let store = Store::new(path);
    let loaded = store.load();
    let (config, error) = match loaded {
        Ok(c) => (c, None),
        Err(e) => (Config::unreadable_default(), Some(e)),
    };
    let renderer = crate::render::Renderer::new()?;
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = crate::channel::SETTINGS_CLASS;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let dpi = GetDpiForSystem();
        let scale = preview_dpi.unwrap_or(dpi) as f32 / 96.;
        let size = match page {
            WELCOME => (660., 520.),
            WHATS_NEW => (740., 540.),
            _ => (900., 660.),
        };
        let mut bounds = RECT {
            left: 0,
            top: 0,
            right: (size.0 * scale) as i32,
            bottom: (size.1 * scale) as i32,
        };
        AdjustWindowRectExForDpi(&mut bounds, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE::default(), dpi)?;
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        let title = windows::core::HSTRING::from(match page {
            WELCOME => format!("Welcome to {}", crate::channel::NAME),
            WHATS_NEW => "What's new".into(),
            _ => format!("{} Settings", crate::channel::NAME),
        });
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            (GetSystemMetrics(SM_CXSCREEN) - width) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - height) / 2,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let mut state = Settings {
            hwnd,
            renderer,
            store,
            config,
            plugin_store: plugin_store::PluginStore::new(preview),
            plugins_page: Default::default(),
            installed_plugins: None,
            plugin_failures: BTreeMap::new(),
            expanded_plugin_settings: Default::default(),
            controls: Vec::new(),
            catalog: Default::default(),
            sidebar: Vec::new(),
            messages: Vec::new(),
            filter: Editor::default(),
            store_query: Editor::default(),
            focus: None,
            scroll: 0.,
            extent: 0.,
            page: settings_page(page),
            editor: Editor::default(),
            recording: None,
            dragging: None,
            error,
            autostart: !preview && system::autostart_enabled(),
            conflict: system::powertoys_run_enabled().unwrap_or(false),
            preview,
            preview_dpi,
            width: 820.,
            height: 580.,
            folder: String::new(),
            picker: false,
            custom_search: false,
            color: "#1E3A8ABF".into(),
            pending_color: None,
            pending_slider: None,
            welcome: (page == WELCOME).then_some(0),
            tour: (page == WHATS_NEW).then(|| {
                whats_new::Tour::new(
                    startup.unwrap_or_else(crate::whats_new_seen::manual_release),
                    startup.is_some(),
                    false,
                )
            }),
            hover: None,
            tooltip: tooltip::Tooltip::default(),
            focus_visible: false,
            pressed: None,
            updates: Updates::Idle,
            update_notice: Default::default(),
            update_rx: None,
            visuals: visuals::Resources::default(),
            moves: moves::Moves::default(),
        };
        state.renderer.set_dpi(state.dpi());
        if !preview {
            state.refresh_update_notice();
            state.load_available_release();
        } else if std::env::var_os("WISP_SETTINGS_FIXTURE").is_some() {
            state.check_updates();
        }
        state.rebuild();
        state.style();
        HANDLE.with(|h| h.set(hwnd));
        WINDOW.with(|w| *w.borrow_mut() = Some(state));
        #[cfg(debug_assertions)]
        if shot::requested() {
            return Ok(true);
        }
        if startup.is_some() {
            if crate::dock::fullscreen::blocks_startup_window() {
                DestroyWindow(hwnd)?;
                return Ok(false);
            }
            if let Err(error) = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            ) {
                DestroyWindow(hwnd)?;
                return Err(error);
            }
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if page == WHATS_NEW && !preview {
                crate::whats_new_seen::opened(crate::whats_new_seen::manual_release());
            }
        }
        // Windows may refuse the focus to a Wisp the installer just started,
        // which would leave the welcome page behind the browser it came from.
        // What's new never asks for it, and must not open behind the app in use.
        if (page == WELCOME || startup.is_some()) && GetForegroundWindow() != hwnd {
            for above in [HWND_TOPMOST, HWND_NOTOPMOST] {
                let _ = SetWindowPos(hwnd, Some(above), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    Ok(true)
}
/// Isolated visual harness: bypasses launcher startup, mutex, hotkeys and taskbar changes.
pub fn preview(args: &[String]) -> Result<()> {
    let path = args
        .iter()
        .position(|s| s == "--config")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .ok_or_else(|| windows::core::Error::new(E_INVALIDARG, "Preview requires --config PATH"))?;
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let dpi = args
        .iter()
        .position(|s| s == "--dpi")
        .map(|i| {
            args.get(i + 1)
                .and_then(|arg| arg.parse::<u32>().ok())
                .filter(|dpi| (96..=288).contains(dpi))
                .ok_or_else(|| windows::core::Error::new(E_INVALIDARG, "Preview DPI must be between 96 and 288"))
        })
        .transpose()?;
    #[cfg(debug_assertions)]
    shot::prepare(args);
    open_path(page_arg(args), path, dpi, true, None)?;
    #[cfg(debug_assertions)]
    if shot::requested() {
        shot::run(args)?;
        // Skips tearing down the window that was never shown.
        std::process::exit(0);
    }
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
impl Settings {
    fn dpi(&self) -> u32 {
        self.preview_dpi
            .unwrap_or_else(|| unsafe { GetDpiForWindow(self.hwnd) })
            .max(96)
    }

    /// Whether Settings draws dark: the chosen theme, or Windows' own.
    fn dark(&self) -> bool {
        match self.config.theme {
            Theme::Dark => true,
            Theme::Light => false,
            Theme::System => !crate::system::system_uses_light_theme(),
        }
    }
    fn style(&self) {
        let dark = self.dark();
        crate::theme::apply_backdrop(self.hwnd, dark, Backdrop::Solid, false, None);
        // The title bar takes the paper's top edge and ink, so the frame reads as one sheet.
        use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DwmSetWindowAttribute};
        let bgr = |rgb: u32| ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF);
        let (caption, text) = if dark {
            (0x1A1A19, 0xEFEEEA)
        } else {
            (0xF3F2EE, 0x0D0D0D)
        };
        unsafe {
            for (attribute, rgb) in [(DWMWA_CAPTION_COLOR, caption), (DWMWA_TEXT_COLOR, text)] {
                let value = bgr(rgb);
                let _ = DwmSetWindowAttribute(self.hwnd, attribute, (&raw const value).cast(), 4);
            }
        }
    }
    fn check_updates(&mut self) {
        if matches!(self.updates, Updates::Checking | Updates::Installing) {
            return;
        }
        if !self.preview && !crate::channel::NIGHTLY {
            use crate::update_notice::{CHECK_NOW, MESSAGE};
            let sent = unsafe {
                FindWindowW(crate::channel::LAUNCHER_CLASS, None)
                    .and_then(|hwnd| PostMessageW(Some(hwnd), MESSAGE, WPARAM(CHECK_NOW), LPARAM(0)))
            };
            self.updates = if sent.is_ok() {
                Updates::Checking
            } else {
                Updates::Failed("Couldn't check: launcher unavailable".into())
            };
            self.rebuild();
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_rx = Some(rx);
        self.updates = Updates::Checking;
        let hwnd = self.hwnd.0 as usize;
        std::thread::spawn(move || {
            let _ = tx.send(UpdateEvent::Checked(crate::update::check()));
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), UPDATE_DONE, WPARAM(0), LPARAM(0));
            }
        });
    }
    fn install_update(&mut self) {
        if self.preview {
            return;
        }
        let Updates::Available(release) = &self.updates else {
            return;
        };
        let release = release.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_rx = Some(rx);
        self.updates = Updates::Installing;
        let hwnd = self.hwnd.0 as usize;
        crate::update::set_worker(std::thread::spawn(move || {
            crate::update::install(&release, move |result| {
                let installed = result.is_ok();
                let _ = tx.send(UpdateEvent::Installed(result));
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as _)), UPDATE_DONE, WPARAM(0), LPARAM(0));
                    if installed && let Ok(launcher) = FindWindowW(crate::channel::LAUNCHER_CLASS, None) {
                        let _ = PostMessageW(Some(launcher), crate::messages::WM_APP_QUIT, WPARAM(0), LPARAM(0));
                    }
                }
            });
        }));
    }
    fn update_done(&mut self) {
        let event = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(event) = event {
            self.updates = match event {
                UpdateEvent::Checked(Ok(Some(release))) => Updates::Available(release),
                UpdateEvent::Checked(Ok(None)) => Updates::Latest,
                UpdateEvent::Checked(Err(error)) | UpdateEvent::Installed(Err(error)) => Updates::Failed(error),
                UpdateEvent::Installed(Ok(())) => Updates::Installing,
            };
            self.update_rx = None;
            self.rebuild();
        }
    }
    fn refresh_update_notice(&mut self) {
        if self.preview || matches!(self.updates, Updates::Installing) {
            return;
        }
        self.update_notice = crate::app::update_state();
        self.updates = match &self.update_notice.release {
            Some(release) if self.update_notice.available() && release.version() == self.update_notice.version => {
                Updates::Available(release.clone())
            }
            _ if self.update_notice.failure.is_none()
                && self.update_notice.checked_at.is_some()
                && !self.update_notice.available() =>
            {
                Updates::Latest
            }
            _ => Updates::Idle,
        };
    }
    fn load_available_release(&mut self) {
        if matches!(self.page, GENERAL | ABOUT)
            && self.update_notice.available()
            && self.update_notice.release.is_none()
        {
            self.check_updates();
        }
    }
    fn show_page(&mut self, page: usize) {
        if page == WHATS_NEW {
            self.start_tour(false);
            return;
        }
        self.leave_tour();
        let previous = self.page;
        self.cancel_plugin_prompt(false);
        self.reset_plugin_page();
        self.page = settings_page(page);
        self.welcome = (page == WELCOME).then_some(0);
        self.filter.clear();
        self.scroll = 0.;
        if self.page == PLUGINS && previous != PLUGINS {
            self.enter_plugins();
        }
        self.rebuild();
    }

    fn plugins_data(&self) -> &std::path::Path {
        self.store.path.parent().unwrap_or_else(|| std::path::Path::new("."))
    }

    fn rebuild(&mut self) {
        self.ensure_plugin_store();
        if self.tour.is_some() {
            self.layout_tour();
            return;
        }
        if self.page == PLUGINS || !self.filter.text().trim().is_empty() {
            self.plugin_failures = crate::app::plugin_failures();
        }
        let mut sidebar = Vec::with_capacity(SIDEBAR_COUNT);
        sidebar.push(Control::new("find", "", "", Kind::Text(String::new()), true));
        for (id, name) in PAGES {
            sidebar.push(Control::new(
                &format!("nav:{id}"),
                name,
                "",
                Kind::Link(name.into()),
                true,
            ));
        }
        self.sidebar = sidebar;
        let mut messages = std::mem::take(&mut self.messages);
        messages.clear();
        if let Some(error) = &self.error {
            messages.push(Control::new("error", error, "", Kind::Heading, true));
            if self.welcome.is_some() {
                self.config_rows(&mut messages);
            } else {
                messages.push(Control::new(
                    "config-help",
                    "",
                    "",
                    Kind::Link("Config recovery".into()),
                    true,
                ));
            }
        }
        self.messages = messages;
        for (index, (id, name)) in PAGES.into_iter().enumerate() {
            let mut rows = std::mem::take(&mut self.catalog[index]);
            rows.clear();
            if self.welcome.is_none() || index == 0 {
                rows.push(Control::new("group:page", name, "", Kind::Heading, true));
                self.page_rows(id, &mut rows);
            }
            if (matches!(self.updates, Updates::Checking | Updates::Installing)
                || (crate::install::current_manager().is_some() && matches!(self.updates, Updates::Available(_))))
                && let Some(c) = rows.iter_mut().find(|c| c.id == "update-action")
            {
                c.enabled = false;
            }
            self.catalog[index] = rows;
        }
        self.layout_rows();
    }

    /// Reuses the cached controls and their text while the query changes.
    fn layout_rows(&mut self) {
        self.dismiss_tooltip();
        self.hover = None;
        let focused = self.focus.and_then(|i| self.controls.get(i)).cloned();
        let query = self.filter.text().trim();
        let mut plugin_rows = Vec::new();
        if self.welcome.is_none() && (self.page == PLUGINS || !query.is_empty()) {
            self.plugin_rows(&mut plugin_rows, query);
        }
        let rows = &mut self.controls;
        rows.clear();
        rows.extend(self.sidebar.iter().cloned());
        rows.extend(self.messages.iter().cloned());
        if self.welcome.is_some() {
            rows.extend(self.catalog[0].iter().skip(1).cloned());
        } else if query.is_empty() && self.page == PLUGINS {
            rows.extend(plugin_rows);
        } else if query.is_empty() {
            let index = PAGES.iter().position(|&(id, _)| id == self.page).unwrap_or(0);
            rows.extend(self.catalog[index].iter().skip(1).cloned());
        } else {
            for ((page, _), catalog) in PAGES.into_iter().zip(&self.catalog) {
                let Some((header, items)) = catalog.split_first() else {
                    continue;
                };
                if page == PLUGINS {
                    if !plugin_rows.is_empty() {
                        rows.append(&mut plugin_rows);
                    }
                    continue;
                }
                let mut group_matches = false;
                let mut parent_matches = false;
                let mut found = false;
                for (position, row) in items.iter().enumerate() {
                    if controls::section(row) {
                        group_matches = controls::matched(&row.label, query).is_some();
                        parent_matches = false;
                        continue;
                    }
                    let matches = if controls::inline(&row.id) {
                        parent_matches
                    } else {
                        parent_matches = group_matches
                            || row.matches(query)
                            || items
                                .get(position + 1)
                                .is_some_and(|next| controls::inline(&next.id) && next.matches(query));
                        parent_matches
                    };
                    // Update status shows on two pages; list it once.
                    let repeated = || rows.iter().any(|shown| shown.id == row.id);
                    if matches && !repeated() {
                        if !found {
                            rows.push(header.clone());
                            found = true;
                        }
                        rows.push(row.clone());
                    }
                }
            }
        }
        self.extent = if self.welcome.is_none() && query.is_empty() && self.page == PLUGINS {
            let top = if rows.iter().any(|c| c.id == "plugins-back") {
                plugins_page::DETAIL_TOP
            } else {
                controls::HEADER
            };
            plugins_page::layout(&mut rows[SIDEBAR_COUNT..], self.width, top)
        } else {
            controls::layout(&mut rows[SIDEBAR_COUNT..], self.width, self.welcome.is_some())
        };
        let _ = self
            .visuals
            .layout_official_badges(self.renderer.text_factory(), &mut rows[SIDEBAR_COUNT..]);
        if self.welcome.is_some() {
            for c in &mut rows[..SIDEBAR_COUNT] {
                c.enabled = false;
            }
            let footer = (self.height - 50.).max(self.extent);
            for c in &mut rows[SIDEBAR_COUNT..] {
                if matches!(c.id.as_str(), "next" | "back") {
                    let right = self.width - if c.id == "next" { 34. } else { 142. };
                    c.rect = controls::rect(right - 96., footer, right, footer + 34.);
                }
            }
            self.extent = footer + 50.;
        }
        rows[0].rect = controls::rect(24., 76., 160., 108.);
        for (i, c) in rows[1..SIDEBAR_COUNT].iter_mut().enumerate() {
            let y = 132. + i as f32 * 36.;
            c.rect = controls::rect(24., y, 160., y + 34.);
        }
        self.focus = focused.and_then(|old| rows.iter().position(|c| c.id == old.id && c.focusable()));
        self.scroll = self.scroll.clamp(0., (self.extent - self.height).max(0.));
    }

    fn filter_changed(&mut self) {
        self.scroll = 0.;
        self.hover = None;
        self.pressed = None;
        self.ensure_plugin_store();
        self.layout_rows();
    }

    fn scroll_wheel(&mut self, delta: i16) {
        self.dismiss_tooltip();
        self.hover = None;
        self.scroll = (self.scroll - f32::from(delta) / 120. * 48.).clamp(0., (self.extent - self.height).max(0.));
    }

    fn active_editor(&mut self) -> &mut Editor {
        match self.focus.and_then(|i| self.controls.get(i)).map(|c| c.id.as_str()) {
            Some("find") => &mut self.filter,
            Some(controls::STORE_SEARCH) => &mut self.store_query,
            _ => &mut self.editor,
        }
    }

    /// Shows a slider's new value at once and saves it a moment after the
    /// last change. Each save rewrites and syncs config.toml and makes the
    /// launcher reload it, so a drag saves when it pauses or ends, not on
    /// every step.
    fn queue_slider(&mut self, id: &str, value: i64) {
        if self.plugin_setting(id).is_none() && !show_slider(&mut self.config, id, value) {
            return;
        }
        self.pending_slider = Some((id.to_owned(), value));
        if !self.hwnd.is_invalid() {
            unsafe {
                SetTimer(Some(self.hwnd), SLIDER_TIMER, SLIDER_SAVE_DELAY_MS, None);
            }
        }
        // Only the slider's own row shows its value, so the rows are not rebuilt.
        for control in self.controls.iter_mut().chain(self.catalog.iter_mut().flatten()) {
            if control.id == id {
                control.set_slider_value(value);
            }
        }
    }
    fn step_plugin_number(&mut self, index: usize, direction: i64) -> bool {
        let id = self.controls[index].id.clone();
        let Some((plugin, setting)) = self.plugin_setting(&id) else {
            return false;
        };
        let plugin_settings::Kind::Number { min, max, step, .. } = setting.kind else {
            return false;
        };
        let plugin_settings::Value::Number(current) = setting.value(self.config.plugin_settings.get(plugin.as_str()))
        else {
            return false;
        };
        let current = self.editor.text().trim().parse::<i64>().unwrap_or(*current);
        let next = current.saturating_add(direction * step).clamp(min, max);
        self.editor.set_text(&next.to_string());
        self.save(&id, next.into());
        true
    }

    fn slider_step(&self, id: &str) -> i64 {
        match self.plugin_setting(id).map(|(_, setting)| &setting.kind) {
            Some(plugin_settings::Kind::Number { step, .. } | plugin_settings::Kind::Slider { step, .. }) => *step,
            _ => 1,
        }
    }

    fn cancel_slider(&mut self) {
        self.pending_slider = None;
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), SLIDER_TIMER);
            }
        }
    }
    fn flush_slider(&mut self) {
        if let Some((id, value)) = self.pending_slider.take() {
            self.save(&id, value.into());
        }
    }
    fn plugin_setting(&self, control_id: &str) -> Option<(PluginId, &plugin_settings::Setting)> {
        let (id, key) = control_id.strip_prefix("plugin-setting:")?.split_once(':')?;
        let package = self.installed_plugins.as_ref()?.get(id)?;
        Some((
            PluginId::parse(id)?,
            package.settings.iter().find(|setting| setting.key == key)?,
        ))
    }

    /// A file or folder chosen with the Windows picker, if the person picks one.
    fn pick_path(&self, folder: bool) -> Option<PathBuf> {
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            CoUninitialize,
        };
        use windows::Win32::UI::Shell::{
            FOS_FILEMUSTEXIST, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
        };
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let pick = || -> Option<PathBuf> {
            let dialog: IFileOpenDialog =
                unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
            let mut options = unsafe { dialog.GetOptions() }.ok()?;
            options |= FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST;
            if folder {
                options |= FOS_PICKFOLDERS;
            }
            unsafe { dialog.SetOptions(options) }.ok()?;
            unsafe { dialog.Show(Some(self.hwnd)) }.ok()?;
            let item = unsafe { dialog.GetResult() }.ok()?;
            let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
            let path = unsafe { name.to_string() }.ok().map(PathBuf::from);
            unsafe { CoTaskMemFree(Some(name.0.cast())) };
            path
        };
        let path = pick();
        if initialized {
            unsafe { CoUninitialize() };
        }
        path
    }

    fn save(&mut self, key: &str, value: toml_edit::Value) {
        // The saved config replaces the shown one, so a slider still waiting
        // is saved first. A new value for the same slider takes its place.
        if self.pending_slider.as_ref().is_some_and(|(id, _)| id != key) {
            self.flush_slider();
        }
        self.cancel_slider();
        let saved = if let Some((id, setting)) = self.plugin_setting(key) {
            let text = value.as_str().unwrap_or_default();
            let value = match &setting.kind {
                plugin_settings::Kind::Secret => {
                    if text.is_empty() || text == MASKED {
                        return;
                    }
                    crate::plugins::secret::protect(text).map(plugin_settings::Value::Text)
                }
                _ => {
                    let number = match &setting.kind {
                        plugin_settings::Kind::Number { .. } | plugin_settings::Kind::Slider { .. } => {
                            value.as_integer().or_else(|| text.trim().parse().ok())
                        }
                        _ => None,
                    };
                    plugin_settings::Value::read(value.as_bool(), number, value.as_str())
                        .ok_or_else(|| format!("Enter a valid value for {}.", setting.label))
                }
            };
            value.and_then(|value| self.store.set_plugin_setting(id, setting, value))
        } else if let Some(rest) = key.strip_prefix("plugin-shortcut:") {
            match rest.split_once(':') {
                Some((id, shortcut)) => match PluginId::parse(id) {
                    Some(id) => self
                        .store
                        .set_plugin_shortcut(id, shortcut, value.as_str().unwrap_or_default()),
                    None => return,
                },
                None => return,
            }
        } else if let Some(id) = key.strip_prefix("plugin:") {
            self.store
                .set_plugin(id, value.as_bool().expect("plugin switch uses a boolean"))
        } else {
            self.store.set(key, value)
        };
        self.finish_save(saved);
    }

    fn finish_save(&mut self, saved: std::result::Result<Config, String>) {
        match saved {
            Ok(c) => {
                self.config = c;
                self.error = None;
                if !self.preview {
                    system::notify_launcher();
                }
            }
            Err(e) => self.error = Some(e),
        }
        self.style();
        self.rebuild();
    }
    fn commit_text(&mut self) {
        let Some(control) = self.focus.and_then(|i| self.controls.get(i)) else {
            return;
        };
        let (Kind::Text(shown) | Kind::Color(shown)) = &control.kind else {
            return;
        };
        let id = control.id.clone();
        if matches!(id.as_str(), "find" | controls::STORE_SEARCH) {
            return;
        }
        let text = self.editor.text().to_owned();
        match id.as_str() {
            // Leaving a field as it was saves nothing. With an error showing,
            // the save goes ahead, to clear the error or report it again.
            "hotkey" if text == self.config.hotkey && self.error.is_none() => {}
            "dock_hotkey" if text == self.config.dock_hotkey && self.error.is_none() => {}
            "search_url" if text == self.config.search_url && self.error.is_none() => {}
            "hotkey" | "dock_hotkey" | "search_url" => self.save(&id, text.into()),
            _ if id.starts_with("plugin-setting:") || id.starts_with("plugin-shortcut:") => {
                if *shown != text || self.error.is_some() {
                    self.save(&id, text.into());
                }
            }
            "folder" => {
                self.folder = text;
                self.rebuild();
            }
            "dock_color_hex" if text == self.shown_color() && self.error.is_none() => {}
            "dock_color_hex" => self.edit_color(&text, None),
            "red" | "green" | "blue" | "alpha" => {
                if !text.is_empty() {
                    self.edit_color(&text, Some(&id));
                }
                self.rebuild();
                if let Some(Kind::Text(value)) = self.focus.and_then(|i| self.controls.get(i)).map(|c| &c.kind) {
                    self.editor = Editor::default();
                    self.editor.insert(value);
                }
            }
            _ => {}
        }
    }

    fn activate(&mut self, index: usize, delta: i64, popup: bool, choice: Option<usize>) {
        let Some(c) = self.controls.get(index).cloned().filter(|c| c.focusable()) else {
            return;
        };
        if self.tour_action(&c.id) {
            return;
        }
        if let Some(p) = c.id.strip_prefix("nav:").and_then(|s| s.parse::<usize>().ok()) {
            self.autostart = !self.preview && system::autostart_enabled();
            self.recording = None;
            self.show_page(p);
            return;
        }
        if self.plugin_navigation(&c.id) {
            return;
        }
        if let Some(id) = c.id.strip_prefix("plugin-expand:").and_then(PluginId::parse) {
            if !self.expanded_plugin_settings.remove(&id) {
                self.expanded_plugin_settings.insert(id);
            }
            self.layout_rows();
            return;
        }
        if let Some(id) = c.id.strip_prefix("plugin-reset:").and_then(PluginId::parse) {
            self.flush_slider();
            if let Some(package) = self
                .installed_plugins
                .as_ref()
                .and_then(|packages| packages.get(id.as_str()))
            {
                let saved = self
                    .store
                    .reset_plugin_settings(id, &package.settings)
                    .and_then(|_| self.store.reset_plugin_shortcuts(id, &package.shortcuts));
                self.finish_save(saved);
            }
            return;
        }
        if let Some(target) = c.id.strip_prefix("plugin-shortcut-record:") {
            self.recording = Some(format!("plugin-shortcut:{target}"));
            self.rebuild();
            return;
        }
        if let Some(target) = c.id.strip_prefix("plugin-path:") {
            let picked = target.split_once(':').and_then(|(id, key)| {
                let (id, setting) = self.plugin_setting(&format!("plugin-setting:{id}:{key}"))?;
                let plugin_settings::Kind::Path { folder } = &setting.kind else {
                    return None;
                };
                Some((id, setting.key.clone(), *folder))
            });
            if let Some((id, key, folder)) = picked
                && let Some(path) = self.pick_path(folder)
            {
                self.save(
                    &format!("plugin-setting:{}:{}", id.as_str(), key),
                    path.display().to_string().into(),
                );
            }
            return;
        }
        if let Some(target) = c.id.strip_prefix("plugin-secret-clear:") {
            let cleared = target.split_once(':').and_then(|(id, key)| {
                self.plugin_setting(&format!("plugin-setting:{id}:{key}"))
                    .map(|(id, setting)| (id, setting.key.clone()))
            });
            if let Some((id, key)) = cleared {
                self.save(&format!("plugin-setting:{}:{}", id.as_str(), key), "".into());
            }
            return;
        }
        if self.plugin_store_action(&c.id) || self.page_action(&c, delta, popup, choice) {
            return;
        }
        match c.id.as_str() {
            "config-help" => {
                self.page = GENERAL;
                self.filter.clear();
                self.scroll = 0.;
                self.rebuild();
                if let Some(index) = self.controls.iter().position(|c| c.id == "reload") {
                    self.focus_to(Some(index));
                }
            }
            "record" => {
                self.recording = Some("hotkey".into());
                self.rebuild();
            }
            "record_dock" => {
                self.recording = Some("dock_hotkey".into());
                self.rebuild();
            }
            "reload" => {
                self.cancel_color();
                self.cancel_slider();
                match self.store.load() {
                    Ok(c) => {
                        self.config = c;
                        self.error = None;
                    }
                    Err(e) => self.error = Some(e),
                }
                self.style();
                self.rebuild();
            }
            "open-plugins" => match system::open_plugins_folder(self.plugins_data()) {
                Ok(()) if self.plugin_store.editing.is_none() => self.installed_plugins = None,
                Ok(()) => {}
                Err(error) => {
                    self.error = Some(error);
                    self.rebuild();
                }
            },
            "open-config" => {
                if let Err(e) = system::open_config(&self.store.path) {
                    self.error = Some(e);
                    self.rebuild();
                }
            }
            "autostart" => {
                if !self.preview {
                    match system::set_autostart(!self.autostart) {
                        Ok(()) => self.autostart = !self.autostart,
                        Err(e) => self.error = Some(e),
                    }
                }
                self.rebuild();
            }
            "unpin" => {
                match crate::dock::pins::save(&self.store.path.with_file_name("dock-pins.toml"), &[]) {
                    Ok(()) => {
                        if !self.preview {
                            system::notify_launcher()
                        }
                    }
                    Err(e) => self.error = Some(e.to_string()),
                }
                self.rebuild();
            }
            "group-status" => {
                let mut names = self.config.dock_status_group.clone();
                names.extend(self.config.dock_status_icons.clone());
                self.save(
                    if self.config.dock_status_group.is_empty() {
                        "dock_status_group"
                    } else {
                        "dock_status_icons"
                    },
                    toml_edit::Value::Array(names.iter().map(String::as_str).collect()),
                );
            }
            _ => match &c.kind {
                Kind::Toggle(v) => self.save(
                    &c.id,
                    if c.id == "position" {
                        if *v { Position::Center } else { Position::Bottom }.name().into()
                    } else {
                        (if c.id == "dock_autohide" { *v } else { !*v }).into()
                    },
                ),
                Kind::Slider { value, min, max } => {
                    let step = self.slider_step(&c.id);
                    self.queue_slider(
                        &c.id,
                        value.saturating_add(delta.saturating_mul(step)).clamp(*min, *max),
                    );
                }
                Kind::Select { choices, selected } => {
                    let next = self.choose(&c.rect, choices, *selected, delta, popup, choice);
                    if let Some(next) = next
                        && let Some((value, _)) = choices.get(next)
                    {
                        if let Some(name) = c.id.strip_prefix("status:") {
                            let key = if value == "group" {
                                "dock_status_group"
                            } else if value == "icon" {
                                "dock_status_icons"
                            } else if self.config.dock_status_group.iter().any(|s| s == name) {
                                "dock_status_group"
                            } else {
                                "dock_status_icons"
                            };
                            let mut names = if key == "dock_status_group" {
                                self.config.dock_status_group.clone()
                            } else {
                                self.config.dock_status_icons.clone()
                            };
                            names.retain(|s| s != name);
                            if value != "hidden" {
                                names.push(name.into());
                            }
                            self.save(key, toml_edit::Value::Array(names.iter().map(String::as_str).collect()));
                        } else {
                            self.save(&c.id, value.as_str().into());
                        }
                    }
                }
                _ => {}
            },
        }
    }
    fn choose(
        &self,
        rect: &D2D_RECT_F,
        choices: &[(String, String)],
        selected: usize,
        delta: i64,
        popup: bool,
        pointer_choice: Option<usize>,
    ) -> Option<usize> {
        if let Some(choice) = pointer_choice {
            Some(choice)
        } else if popup {
            self.popup(rect, choices, selected)
        } else {
            let start = if selected < choices.len() {
                selected as i64
            } else if delta > 0 {
                -1
            } else {
                0
            };
            Some((start + delta).rem_euclid(choices.len() as i64) as usize)
        }
    }

    fn popup(&self, r: &D2D_RECT_F, choices: &[(String, String)], selected: usize) -> Option<usize> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (i, (_, label)) in choices.iter().enumerate() {
                let label = windows::core::HSTRING::from(label);
                let _ = AppendMenuW(
                    menu,
                    MF_STRING | if i == selected { MF_CHECKED } else { MF_UNCHECKED },
                    i + 1,
                    PCWSTR(label.as_ptr()),
                );
            }
            // The menu opens under the select box, or above it near the screen's bottom.
            let scale = self.dpi() as f32 / 96.;
            let field = controls::select_field(r);
            let mut corners = [
                POINT {
                    x: (field.left * scale) as i32,
                    y: ((field.top - self.scroll) * scale) as i32,
                },
                POINT {
                    x: (field.right * scale) as i32,
                    y: ((field.bottom - self.scroll) * scale) as i32,
                },
            ];
            for pt in &mut corners {
                let _ = ClientToScreen(self.hwnd, pt);
            }
            let params = TPMPARAMS {
                cbSize: std::mem::size_of::<TPMPARAMS>() as u32,
                rcExclude: RECT {
                    left: corners[0].x,
                    top: corners[0].y,
                    right: corners[1].x,
                    bottom: corners[1].y,
                },
            };
            let result = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_VERTICAL).0,
                corners[0].x,
                corners[1].y + (2. * scale) as i32,
                self.hwnd,
                Some(&params),
            )
            .0;
            let _ = DestroyMenu(menu);
            if result > 0 { Some(result as usize - 1) } else { None }
        }
    }
    fn focus_to(&mut self, next: Option<usize>) {
        let next_id = next.and_then(|i| self.controls.get(i)).map(|c| c.id.clone());
        self.commit_text();
        let next = next_id.and_then(|id| self.controls.iter().position(|c| c.id == id && c.focusable()));
        self.recording = None;
        self.focus = next;
        if let Some(c) = next.and_then(|i| self.controls.get(i)) {
            let secret = self
                .plugin_setting(&c.id)
                .is_some_and(|(_, setting)| matches!(&setting.kind, plugin_settings::Kind::Secret));
            if !matches!(c.id.as_str(), "find" | controls::STORE_SEARCH)
                && let Kind::Text(text) | Kind::Color(text) = &c.kind
            {
                self.editor = Editor::default();
                if !secret {
                    self.editor.insert(text);
                }
            }
            if next.is_some_and(|i| i >= SIDEBAR_COUNT) {
                let bounds = c.rect;
                let top = self.content_top();
                if bounds.top < self.scroll + top {
                    self.scroll = (bounds.top - top).max(0.);
                }
                if bounds.bottom > self.scroll + self.height {
                    self.scroll = bounds.bottom - self.height;
                }
            }
        }
    }
    fn key(&mut self, vk: u16) {
        self.dismiss_tooltip();
        let pressed = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0 as i32) < 0 };
        let shift = pressed(VK_SHIFT);
        let ctrl = pressed(VK_CONTROL);
        if let Some(target) = self.recording.clone() {
            if vk == VK_ESCAPE.0 {
                self.recording = None;
                self.rebuild();
                return;
            }
            if [VK_SHIFT.0, VK_CONTROL.0, VK_MENU.0, VK_LWIN.0, VK_RWIN.0].contains(&vk) {
                return;
            }
            let key = match vk {
                0x20 => "Space".into(),
                0x0d => "Enter".into(),
                0x09 => "Tab".into(),
                0x2d => "Insert".into(),
                0x2e => "Delete".into(),
                0x24 => "Home".into(),
                0x23 => "End".into(),
                0x21 => "PageUp".into(),
                0x22 => "PageDown".into(),
                0xc0 => "`".into(),
                0xbd => "-".into(),
                0xbb => "=".into(),
                0xdb => "[".into(),
                0xdd => "]".into(),
                0xdc => "\\".into(),
                0xba => ";".into(),
                0xde => "'".into(),
                0xbc => ",".into(),
                0xbe => ".".into(),
                0xbf => "/".into(),
                0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
                0x30..=0x5a => (vk as u8 as char).to_string(),
                _ => {
                    self.error = Some("Use a letter, number, Space, Enter or F1-F24, or type the shortcut.".into());
                    self.rebuild();
                    return;
                }
            };
            let mut parts = Vec::new();
            for (on, name) in [
                (ctrl, "Ctrl"),
                (pressed(VK_MENU), "Alt"),
                (shift, "Shift"),
                (pressed(VK_LWIN) || pressed(VK_RWIN), "Win"),
            ] {
                if on {
                    parts.push(name.to_string());
                }
            }
            parts.push(key);
            self.recording = None;
            self.save(&target, parts.join("+").into());
            return;
        }
        if vk == VK_ESCAPE.0 && self.plugin_store.confirmation.is_some() {
            self.cancel_plugin_prompt(true);
            return;
        }
        if vk == VK_ESCAPE.0 && self.is_plugin_detail() && self.leave_plugin_detail() {
            return;
        }
        if vk == VK_ESCAPE.0 && !self.filter.text().is_empty() {
            self.focus_to(Some(0));
            self.filter.clear();
            self.filter_changed();
            return;
        }
        if vk == VK_ESCAPE.0 && self.page == PLUGINS && !self.store_query.text().is_empty() {
            self.store_query.clear();
            self.layout_rows();
            return;
        }
        if vk == VK_ESCAPE.0 && self.picker {
            self.picker = false;
            self.rebuild();
            return;
        }
        if vk == VK_TAB.0 {
            self.focus_visible = true;
            let next = controls::next_focus(&self.controls, self.focus, shift);
            self.focus_to(next);
            self.focus_tooltip();
            return;
        }
        if vk == VK_PRIOR.0 {
            self.scroll = (self.scroll - self.height + 48.).max(0.);
            return;
        }
        if vk == VK_NEXT.0 {
            self.scroll = (self.scroll + self.height - 48.).min((self.extent - self.height).max(0.));
            return;
        }
        let Some(i) = self.focus else { return };
        let text = self
            .controls
            .get(i)
            .is_some_and(|c| matches!(c.kind, Kind::Text(_) | Kind::Color(_)));
        if text {
            match vk {
                0x0d => {
                    self.commit_text();
                    if self.controls.get(i).is_some_and(|c| c.id == "folder") {
                        self.add_folder(&self.folder.clone());
                    }
                }
                0x08 => {
                    self.active_editor().backspace(ctrl);
                }
                0x2e => {
                    self.active_editor().delete(ctrl);
                }
                0x26 | 0x28 if self.step_plugin_number(i, if vk == 0x26 { 1 } else { -1 }) => {}
                0x25 => self.active_editor().left(ctrl, shift),
                0x27 => self.active_editor().right(ctrl, shift),
                0x24 => self.active_editor().home(shift),
                0x23 => self.active_editor().end(shift),
                0x41 if ctrl => self.active_editor().select_all(),
                0x43 | 0x58 if ctrl => {
                    let hwnd = self.hwnd;
                    let _ = crate::system::set_clipboard(hwnd, self.active_editor().selected_text());
                    if vk == 0x58 {
                        self.active_editor().insert("");
                    }
                }
                0x56 if ctrl => {
                    if let Some(text) = crate::system::get_clipboard(self.hwnd) {
                        self.active_editor().insert(&text);
                    }
                }
                _ => {}
            }
            if matches!(vk, 0x08 | 0x2e | 0x58 | 0x56) {
                self.text_changed();
            }
        } else {
            match vk {
                0x20 | 0x0d => self.activate(i, 1, true, None),
                0x26 | 0x28 if self.controls.get(i).is_some_and(|c| c.id.starts_with("remove:")) => {
                    let next = if vk == 0x26 { i.checked_sub(1) } else { Some(i + 1) };
                    if let Some(next) =
                        next.filter(|n| self.controls.get(*n).is_some_and(|c| c.id.starts_with("remove:")))
                    {
                        self.focus_to(Some(next));
                    }
                }
                0x25 | 0x26
                    if self
                        .controls
                        .get(i)
                        .is_some_and(|c| matches!(c.kind, Kind::Slider { .. } | Kind::Select { .. })) =>
                {
                    self.activate(i, -1, false, None)
                }
                0x27 | 0x28
                    if self
                        .controls
                        .get(i)
                        .is_some_and(|c| matches!(c.kind, Kind::Slider { .. } | Kind::Select { .. })) =>
                {
                    self.activate(i, 1, false, None)
                }
                _ => {}
            }
        }
    }
    fn paint(&mut self) -> Result<()> {
        if let Some(page) = PENDING_PAGE.with(Cell::take) {
            self.show_page(page);
        }
        let mut rect = RECT::default();
        unsafe {
            GetClientRect(self.hwnd, &mut rect)?;
        }
        self.renderer
            .resize(rect.right.max(1) as u32, rect.bottom.max(1) as u32);
        let scale = self.dpi() as f32 / 96.;
        let (width, height) = (rect.right as f32 / scale, rect.bottom as f32 / scale);
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            self.rebuild();
        }
        self.fetch_visible_plugin_art();
        self.update_moves();
        let mut renderer_state = std::mem::take(&mut self.visuals);
        // The renderer owns BeginDraw/EndDraw and recreates a lost target.
        // Drawing needs the rest of Settings as read-only state.
        let checked = self.update_notice.checked_at.is_some();
        let status = match self.updates {
            Updates::Idle if !checked => "",
            Updates::Idle | Updates::Failed(_) => "update check unavailable",
            Updates::Checking => "checking for updates",
            Updates::Latest if crate::channel::NIGHTLY => "nightly build",
            Updates::Latest => "up to date",
            Updates::Available(_) => "update available",
            Updates::Installing => "installing update",
        };
        let footer = if status.is_empty() {
            env!("CARGO_PKG_VERSION").into()
        } else {
            format!("{} · {status}", env!("CARGO_PKG_VERSION"))
        };
        let scene = visuals::Scene {
            size: (self.width, self.height),
            dark: self.dark(),
            highlight: self.config.highlight(),
            page: self.page,
            welcome: self.welcome,
            tour: self.tour.as_ref(),
            footer: &footer,
            rows: &self.controls,
            plugin_icons: &self.plugin_store.icons,
            plugin_pictures: &self.plugin_store.pictures,
            plugin_updates: self.plugin_store.updates.len(),
            content_top: self.content_top(),
            scroll: self.moves.scroll(),
            moves: &self.moves,
            extent: self.extent,
            editor: &self.editor,
            filter: &self.filter,
            store_query: &self.store_query,
            focus: self.focus,
            focus_visible: self.focus_visible,
            hover: self.hover.filter(|_| self.dragging.is_none()),
            pressed: self.pressed,
            tooltip: self.visible_tooltip(),
        };
        let result = self.renderer.settings_canvas(self.hwnd, |rt, dw| {
            renderer_state.draw(rt, dw, &scene)?;
            #[cfg(debug_assertions)]
            shot::save(rt)?;
            Ok(())
        });
        self.visuals = renderer_state;
        result
    }
}
/// The value under the pointer at `x` DIPs on a slider's track, which is
/// inset 16 DIPs from the row's sides.
/// Puts a slider's value in the config Settings shows. False if `id` is not
/// a slider's setting.
fn show_slider(config: &mut Config, id: &str, value: i64) -> bool {
    let Ok(value) = u32::try_from(value) else {
        return false;
    };
    match id {
        "dock_icon_size" => config.dock_icon_size = value as usize,
        "max_results" => config.max_results = value as usize,
        "transparency" => config.transparency = value,
        "dock_margin" => config.dock_margin = value,
        _ => return false,
    }
    true
}
fn slider_value(row: &D2D_RECT_F, min: i64, max: i64, step: i64, x: f32) -> i64 {
    let track = controls::slider_track(row);
    let along = ((x - track.left) / (track.right - track.left)).clamp(0., 1.);
    if along == 1. {
        return max;
    }
    let offset = (along * (max - min) as f32 / step as f32).round() as i64;
    min.saturating_add(offset.saturating_mul(step)).min(max)
}
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        HANDLE.with(|h| h.set(HWND::default()));
        PENDING_PAGE.with(|p| p.set(None));
        let preview = WINDOW.with(|w| {
            w.try_borrow_mut()
                .ok()
                .and_then(|mut w| w.take())
                .is_some_and(|s| s.preview)
        });
        if preview {
            unsafe {
                PostQuitMessage(0);
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    if msg == WM_GETMINMAXINFO {
        unsafe {
            let dpi = GetDpiForWindow(hwnd) as i32;
            let info = &mut *(lp.0 as *mut MINMAXINFO);
            info.ptMinTrackSize = POINT {
                x: 700 * dpi / 96,
                y: 420 * dpi / 96,
            };
        }
        return LRESULT(0);
    }
    let handled = WINDOW.with(|w| {
        let Ok(mut w) = w.try_borrow_mut() else { return false };
        let Some(s) = w.as_mut() else { return false };
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                }
                if let Err(e) = s.paint() {
                    s.error = Some(format!("Cannot draw Settings: {e}"));
                }
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                    if s.moves.active() {
                        // Input comes before the next frame, and a refresh passes between two.
                        if windows::Win32::Graphics::Dwm::DwmFlush().is_err() {
                            std::thread::sleep(std::time::Duration::from_millis(16));
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return true;
            }
            WM_SIZE => {
                s.renderer
                    .resize((lp.0 as u32) & 0xffff, ((lp.0 as u32) >> 16) & 0xffff);
                s.sync_tour_motion();
            }
            WM_SHOWWINDOW if s.tour.is_some() => s.sync_tour_motion(),
            WM_DPICHANGED if s.preview_dpi.is_none() => {
                s.renderer.set_dpi((wp.0 & 0xffff) as u32);
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            UPDATE_DONE if wp.0 == BACKGROUND_UPDATE => {
                s.refresh_update_notice();
                s.rebuild();
            }
            UPDATE_DONE => s.update_done(),
            plugin_store::STORE_DONE if s.plugin_store_done() => {}
            plugin_store::STORE_DONE => return true,
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                s.style();
                s.sync_tour_motion();
            }
            WM_ACTIVATE if wp.0 & 0xffff != WA_INACTIVE as usize => {
                s.tour_reached();
                s.rebuild();
            }
            WM_SYSKEYDOWN
                if wp.0 == VK_LEFT.0 as usize
                    && lp.0 & (1 << 29) != 0
                    && s.is_plugin_detail()
                    && s.recording.is_none() =>
            {
                s.leave_plugin_detail();
            }
            WM_XBUTTONDOWN if wp.0 >> 16 == 1 && s.is_plugin_detail() => {
                s.leave_plugin_detail();
            }
            WM_SYSKEYDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN
            | WM_NCMBUTTONDOWN | WM_NCXBUTTONDOWN
                if msg != WM_SYSKEYDOWN || s.recording.is_none() =>
            {
                if s.dismiss_tooltip() {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return false;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => s.key(wp.0 as u16),
            WM_CHAR => {
                if wp.0 >= 32 {
                    s.dismiss_tooltip();
                }
                if s.focus
                    .and_then(|i| s.controls.get(i))
                    .is_some_and(|c| matches!(c.id.as_str(), "red" | "green" | "blue" | "alpha"))
                    && wp.0 >= 32
                    && !(48..=57).contains(&wp.0)
                {
                    return true;
                }
                let editing = s
                    .focus
                    .and_then(|i| s.controls.get(i))
                    .is_some_and(|c| matches!(c.kind, Kind::Text(_) | Kind::Color(_)));
                if s.recording.is_none() {
                    if editing && s.active_editor().push_utf16(wp.0 as u16) {
                        s.text_changed();
                    } else if !editing && wp.0 == b'/' as usize && s.welcome.is_none() && s.tour.is_none() {
                        s.focus_to(Some(0));
                    }
                }
            }
            WM_TIMER if wp.0 == plugin_store::CONFIRM_TIMER => {
                if !s.expire_plugin_prompt(std::time::Instant::now()) {
                    return true;
                }
            }
            WM_TIMER if wp.0 == COLOR_TIMER => {
                s.flush_color();
            }
            WM_TIMER if wp.0 == SLIDER_TIMER => {
                s.flush_slider();
            }
            WM_TIMER if wp.0 == tooltip::TIMER => {
                if !s.show_hover_tooltip(std::time::Instant::now()) {
                    return true;
                }
            }
            WM_TIMER if wp.0 == whats_new::ANIMATION_TIMER => s.sync_tour_motion(),
            WM_CLOSE => {
                s.flush_color();
                s.flush_slider();
                s.commit_text();
                return false;
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                s.pressed = None;
                // The drag is over: save where it ended.
                if s.dragging.take().is_some() {
                    s.flush_slider();
                }
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            WM_MOUSEMOVE if s.dragging.is_some() => {
                let id = s.dragging.clone().unwrap_or_default();
                if let Some(c) = s.controls.iter().find(|c| c.id == id)
                    && let Kind::Slider { min, max, value } = &c.kind
                {
                    let scale = s.dpi() as f32 / 96.;
                    let x = (lp.0 as u16 as i16) as f32 / scale;
                    let next = slider_value(&c.rect, *min, *max, s.slider_step(&c.id), x);
                    if next != *value {
                        s.queue_slider(&id, next);
                    }
                }
            }
            WM_MOUSEMOVE => {
                let hover = s.hit(lp);
                let tooltip_changed = s.hover_tooltip(lp, std::time::Instant::now());
                // Ignore synthetic moves from a pointer that is not over this window.
                let mut cursor = POINT::default();
                let over = unsafe { GetCursorPos(&mut cursor).is_ok() && WindowFromPoint(cursor) == hwnd };
                if over {
                    unsafe {
                        let mut track = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            ..Default::default()
                        };
                        let _ = TrackMouseEvent(&mut track);
                    }
                }
                // Only a move onto another row changes what is drawn.
                if std::mem::replace(&mut s.hover, hover) == hover && !tooltip_changed {
                    return true;
                }
            }
            windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                s.dismiss_tooltip();
                s.hover = None;
                s.pressed = None;
            }
            WM_MOUSEWHEEL => {
                s.scroll_wheel((wp.0 >> 16) as u16 as i16);
            }
            WM_KILLFOCUS => {
                s.dismiss_tooltip();
                s.recording = None;
                s.flush_slider();
                s.commit_text();
            }
            WM_LBUTTONDOWN => {
                s.dismiss_tooltip();
                let scale = s.dpi() as f32 / 96.;
                let x = (lp.0 as u16 as i16) as f32 / scale;
                let hit = s.hit(lp);
                s.pressed = hit;
                s.focus_visible = false;
                if hit.is_some() {
                    s.focus_to(hit);
                }
                if let Some(i) = s.focus.filter(|_| hit.is_some()) {
                    if let Some(c) = s.controls.get(i)
                        && let Kind::Slider { min, max, .. } = &c.kind
                    {
                        let value = slider_value(&c.rect, *min, *max, s.slider_step(&c.id), x);
                        s.dragging = Some(c.id.clone());
                        unsafe {
                            SetCapture(hwnd);
                        }
                        s.queue_slider(&c.id.clone(), value);
                    } else if !s
                        .controls
                        .get(i)
                        .is_some_and(|c| matches!(c.kind, Kind::Text(_) | Kind::Color(_)))
                    {
                        let choice = s.controls.get(i).and_then(|c| controls::choice_at(c, x));
                        s.activate(i, 1, true, choice);
                    }
                }
            }
            _ => return false,
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        true
    });
    if handled {
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WindowListMode;
    use std::result::Result;
    fn fixture(path: PathBuf) -> Settings {
        let store = Store::new(path);
        store.ensure_exists().unwrap();
        let config = store.load().unwrap();
        let mut s = Settings {
            hwnd: HWND::default(),
            renderer: crate::render::Renderer::new().unwrap(),
            store,
            config,
            plugin_store: plugin_store::PluginStore::new(false),
            plugins_page: Default::default(),
            installed_plugins: None,
            plugin_failures: BTreeMap::new(),
            expanded_plugin_settings: Default::default(),
            controls: Vec::new(),
            catalog: Default::default(),
            sidebar: Vec::new(),
            messages: Vec::new(),
            filter: Editor::default(),
            store_query: Editor::default(),
            focus: None,
            scroll: 0.,
            extent: 0.,
            page: 0,
            editor: Editor::default(),
            recording: None,
            dragging: None,
            error: None,
            autostart: false,
            conflict: false,
            preview: true,
            preview_dpi: None,
            width: 820.,
            height: 580.,
            folder: String::new(),
            picker: false,
            custom_search: false,
            color: "#1E3A8ABF".into(),
            pending_color: None,
            pending_slider: None,
            welcome: None,
            tour: None,
            hover: None,
            tooltip: tooltip::Tooltip::default(),
            focus_visible: false,
            pressed: None,
            updates: Updates::Idle,
            update_notice: Default::default(),
            update_rx: None,
            visuals: visuals::Resources::default(),
            moves: moves::Moves::default(),
        };
        s.plugin_store.backend.fetch = |_| plugin_store::fixture_index();
        s.rebuild();
        s
    }
    fn activate(s: &mut Settings, id: &str, delta: i64) {
        let i = s.controls.iter().position(|c| c.id == id).unwrap();
        s.activate(i, delta, false, None);
        assert!(s.error.is_none(), "{:?}", s.error);
    }
    #[test]
    fn appearance_search_about_and_welcome_use_shared_store_and_focus_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.page = 1;
        s.rebuild();
        activate(&mut s, "theme", 1);
        activate(&mut s, "backdrop", 1);
        activate(&mut s, "dock_margin", 99);
        activate(&mut s, "custom-color", 1);
        activate(&mut s, "picker", 1);
        s.edit_color("12", Some("red"));
        s.edit_color("#112233", None);
        assert_eq!(s.pending_color.as_deref(), Some("#112233BF"));
        assert_eq!(s.store.load().unwrap().dock_color, "#1E3A8ABF");
        s.flush_color();

        let c = s.store.load().unwrap();
        assert_eq!(c.theme, Theme::Dark);
        assert_eq!(c.backdrop, Backdrop::Mica);
        assert_eq!(c.dock_margin, 24);
        assert_eq!(c.dock_color, "#112233BF");
        let red = s.controls.iter().find(|c| c.id == "red").unwrap().rect;
        let alpha = s.controls.iter().find(|c| c.id == "alpha").unwrap().rect;
        assert_eq!(red.top, alpha.top);
        assert!(red.right <= alpha.left);
        s.edit_color("#AABBCCDD", None);
        s.cancel_color();
        s.flush_color();
        assert_eq!(s.store.load().unwrap().dock_color, "#112233BF");
        s.edit_color("256", Some("green"));
        assert!(s.error.is_some());
        s.error = None;
        s.page = LAUNCHER;
        s.rebuild();
        activate(&mut s, "max_results", 99);
        s.flush_slider();
        assert_eq!(s.store.load().unwrap().max_results, 20);
        activate(&mut s, "show_recent", 1);
        assert!(!s.store.load().unwrap().clear_search);
        activate(&mut s, "clear_search", 1);
        assert!(s.store.load().unwrap().clear_search);
        activate(&mut s, "file_search", 1);
        assert!(
            s.controls
                .iter()
                .filter(|c| c.id == "file_search_everything" || c.id == "folder" || c.id.starts_with("remove:"))
                .all(|c| !c.focusable())
        );
        activate(&mut s, "file_search", 1);
        activate(&mut s, "file_search_everything", 1);
        s.add_folder(" sample ");
        assert!(s.store.load().unwrap().file_search_exclude.contains(&"sample".into()));
        s.add_folder("SAMPLE");
        assert!(s.error.is_some());
        s.add_folder("a/b");
        assert!(s.error.is_some());
        s.save("search_url", "invalid".into());
        assert!(s.error.is_some());
        s.save("search_url", "https://example.com/?q={query}".into());
        assert_eq!(s.store.load().unwrap().search_url, "https://example.com/?q={query}");
        let index = s.config.file_search_exclude.iter().position(|v| v == "sample").unwrap();
        activate(&mut s, &format!("remove:{index}"), 1);
        assert!(!s.store.load().unwrap().file_search_exclude.contains(&"sample".into()));
        for (page, _) in PAGES {
            s.page = page;
            s.rebuild();
            let expected: Vec<_> = s
                .controls
                .iter()
                .enumerate()
                .filter(|(_, c)| c.focusable())
                .map(|(i, _)| i)
                .collect();
            let mut focus = None;
            for index in &expected {
                focus = controls::next_focus(&s.controls, focus, false);
                assert_eq!(focus, Some(*index));
            }
            assert_eq!(
                controls::next_focus(&s.controls, focus, false),
                expected.first().copied()
            );
        }
        s.page = 1;
        s.rebuild();
        let ids: Vec<_> = s
            .controls
            .iter()
            .filter(|c| c.focusable())
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "find",
                "nav:0",
                "nav:5",
                "nav:2",
                "nav:1",
                "nav:6",
                "nav:3",
                "theme",
                "backdrop",
                "transparency",
                "highlight_color",
                "custom-color",
                "preset",
                "picker",
                "dock_color_hex",
                "red",
                "green",
                "blue",
                "dock_icon_size",
                "dock_margin",
            ]
        );
        let before = std::fs::read_to_string(&s.store.path).unwrap();
        s.page = 3;
        s.rebuild();
        assert!(s.controls.iter().any(|c| c.id == "version"));
        assert!(s.controls.iter().any(|c| c.id == "update-action"));
        assert!(
            !s.controls
                .iter()
                .any(|c| c.id == "check_for_updates" || c.id == "open-config")
        );
        assert_eq!(before, std::fs::read_to_string(&s.store.path).unwrap());
        s.welcome = Some(0);
        s.rebuild();
        assert_eq!(
            controls::next_focus(&s.controls, None, false),
            s.controls.iter().position(|c| c.id == "layout")
        );
        activate(&mut s, "layout", 1);
        let c = s.store.load().unwrap();
        assert!(!c.dock && !c.hide_taskbar);
        activate(&mut s, "layout", 1);
        let c = s.store.load().unwrap();
        assert!(c.dock && c.hide_taskbar);
        activate(&mut s, "next", 1);
        activate(&mut s, "win_key", 1);
        assert_eq!(s.welcome, Some(1));
        activate(&mut s, "next", 1);
        assert_eq!(s.welcome, Some(2));
        activate(&mut s, "back", 1);
        assert_eq!(s.welcome, Some(1));
    }
    #[test]
    fn general_actions_persist_correct_keys_and_inverse_values_without_losing_external_edits() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        let text = std::fs::read_to_string(&s.store.path).unwrap();
        std::fs::write(&s.store.path, format!("# user comment\nunknown=42\n{text}")).unwrap();
        activate(&mut s, "win_key", 1);
        assert!(s.store.load().unwrap().win_key);
        assert!(!s.controls.iter().find(|c| c.id == "hotkey").unwrap().focusable());
        activate(&mut s, "win_key", 1);
        s.page = DOCK;
        s.rebuild();
        activate(&mut s, "win_number_keys", 1);
        assert!(!s.store.load().unwrap().win_number_keys);
        activate(&mut s, "dock_autohide", 1);
        assert!(!s.store.load().unwrap().dock_autohide);
        assert!(
            !s.controls
                .iter()
                .find(|c| c.id == "dock_dodge_windows")
                .unwrap()
                .focusable()
        );
        activate(&mut s, "dock_autohide", 1);
        activate(&mut s, "dock_dodge_windows", 1);
        assert!(!s.store.load().unwrap().dock_over_fullscreen);
        activate(&mut s, "dock_over_fullscreen", 1);
        assert!(s.store.load().unwrap().dock_over_fullscreen);
        activate(&mut s, "dock_search_button", 1);
        activate(&mut s, "window_list", 1);
        activate(&mut s, "hide_taskbar", 1);
        s.page = LAUNCHER;
        s.rebuild();
        activate(&mut s, "position", 1);
        s.page = GENERAL;
        s.rebuild();
        activate(&mut s, "check_for_updates", 1);
        s.page = APPEARANCE;
        s.rebuild();
        activate(&mut s, "dock_icon_size", 99);
        s.flush_slider();
        let c = s.store.load().unwrap();
        assert!(!c.dock_dodge_windows);
        assert!(!c.dock_search_button);
        assert_eq!(c.dock_icon_size, 40);
        assert_eq!(c.window_list, WindowListMode::Multiple);
        assert!(!c.hide_taskbar);
        assert_eq!(c.position, Position::Center);
        assert!(!c.check_for_updates);
        s.page = DOCK;
        s.rebuild();
        activate(&mut s, "dock", 1);
        assert!(!s.store.load().unwrap().dock);
        assert!(!s.controls.iter().find(|c| c.id == "dock_screen").unwrap().focusable());
        let saved = std::fs::read_to_string(&s.store.path).unwrap();
        assert!(saved.contains("# user comment"));
        assert!(saved.contains("unknown=42"));
    }
    #[test]
    fn a_slider_drag_shows_each_step_and_saves_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        let before = std::fs::read_to_string(&s.store.path).unwrap();
        s.page = APPEARANCE;
        s.rebuild();
        let shown = |s: &Settings| {
            s.controls
                .iter()
                .find_map(|c| match c.kind {
                    Kind::Slider { value, .. } if c.id == "dock_icon_size" => Some(value),
                    _ => None,
                })
                .unwrap()
        };
        for size in 33..=38 {
            s.queue_slider("dock_icon_size", size);
            assert_eq!((shown(&s), s.config.dock_icon_size), (size, size as usize));
            assert_eq!(std::fs::read_to_string(&s.store.path).unwrap(), before);
        }
        s.flush_slider();
        assert_eq!(s.store.load().unwrap().dock_icon_size, 38);
        assert_eq!(shown(&s), 38);
        // Nothing waits after the save, so a second flush writes nothing.
        let saved = std::fs::read_to_string(&s.store.path).unwrap();
        s.flush_slider();
        assert_eq!(std::fs::read_to_string(&s.store.path).unwrap(), saved);
        // Another setting saved mid-drag keeps the slider's value.
        s.queue_slider("dock_icon_size", 26);
        activate(&mut s, "theme", 1);
        let c = s.store.load().unwrap();
        assert_eq!((c.dock_icon_size, c.theme), (26, Theme::Dark));
        assert_eq!(shown(&s), 26);
        // Reloading drops a value that was never saved.
        s.queue_slider("dock_icon_size", 40);
        s.flush_slider();
        s.queue_slider("dock_icon_size", 30);
        s.error = Some("shown so that Reload config is offered".into());
        s.rebuild();
        let recovery = s.controls.iter().position(|c| c.id == "config-help").unwrap();
        s.activate(recovery, 1, false, None);
        assert_eq!(s.page, GENERAL);
        assert_eq!(
            s.focus.and_then(|i| s.controls.get(i)).map(|c| c.id.as_str()),
            Some("reload")
        );
        activate(&mut s, "reload", 1);
        s.page = APPEARANCE;
        s.rebuild();
        assert_eq!((shown(&s), s.store.load().unwrap().dock_icon_size), (40, 40));
        s.flush_slider();
        assert_eq!(s.store.load().unwrap().dock_icon_size, 40);
    }

    #[test]
    fn search_engines_save_their_url_and_custom_shows_the_field() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.page = LAUNCHER;
        s.rebuild();
        let engine = |s: &Settings| match &s.controls.iter().find(|c| c.id == "search_engine").unwrap().kind {
            Kind::Select { choices, selected } => choices[*selected].1.clone(),
            _ => unreachable!(),
        };
        assert_eq!(engine(&s), "Google");
        activate(&mut s, "search_engine", 1);
        assert_eq!(engine(&s), "Bing");
        assert_eq!(
            s.store.load().unwrap().search_url,
            "https://www.bing.com/search?q={query}"
        );
        s.save("search_url", "https://example.com/?q={query}".into());
        assert_eq!(engine(&s), "Custom");
        assert!(s.controls.iter().any(|c| c.id == "search_url"));
        // Every listed URL passes the check a typed one gets.
        for _ in 0..7 {
            activate(&mut s, "search_engine", 1);
            assert!(!s.controls.iter().any(|c| c.id == "search_url"));
        }
        activate(&mut s, "search_engine", 1);
        assert_eq!(engine(&s), "Custom");
    }

    #[test]
    fn text_fields_save_when_left_and_only_if_changed() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.page = 2;
        s.rebuild();
        assert!(!s.controls.iter().any(|c| c.id == "search_url"));
        let before = std::fs::read_to_string(&s.store.path).unwrap();
        activate(&mut s, "search_engine", -1);
        assert_eq!(std::fs::read_to_string(&s.store.path).unwrap(), before);
        let modified = || {
            std::fs::metadata(dir.path().join("config.toml"))
                .unwrap()
                .modified()
                .unwrap()
        };
        let written = modified();
        let field = s.controls.iter().position(|c| c.id == "search_url").unwrap();
        s.focus_to(Some(field));
        // Leaving the field untouched writes nothing.
        s.commit_text();
        assert_eq!(modified(), written);
        // Typing checks the text and shows what is wrong, without saving.
        s.editor.select_all();
        s.editor.insert("https://example.com/?q=");
        s.text_changed();
        assert!(s.error.is_some());
        s.editor.insert("{query}");
        s.text_changed();
        assert!(s.error.is_none());
        assert_eq!(std::fs::read_to_string(&s.store.path).unwrap(), before);
        s.commit_text();
        assert_eq!(s.store.load().unwrap().search_url, "https://example.com/?q={query}");
        // An error left by a rejected value clears when the field is left as saved.
        s.editor.select_all();
        s.editor.insert("https://example.com");
        s.commit_text();
        assert!(s.error.is_some());
        s.editor.select_all();
        s.editor.insert("https://example.com/?q={query}");
        s.commit_text();
        assert!(s.error.is_none());
    }

    #[test]
    fn window_list_choices_cycle_through_previews_and_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.page = DOCK;
        s.rebuild();
        for expected in ["multiple", "always", "off", "thumbnails"] {
            activate(&mut s, "window_list", 1);
            assert_eq!(s.store.load().unwrap().window_list.name(), expected);
        }
    }

    #[test]
    fn general_status_transfer_shortcut_validation_and_screen_choice_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.page = DOCK;
        s.rebuild();
        activate(&mut s, "status:sound", 1);
        let c = s.store.load().unwrap();
        assert!(!c.dock_status_group.contains(&"sound".into()));
        assert!(c.dock_status_icons.contains(&"sound".into()));
        activate(&mut s, "status:sound", 1);
        assert!(!s.store.load().unwrap().dock_status_icons.contains(&"sound".into()));
        activate(&mut s, "dock_screen", 1);
        assert_eq!(s.store.load().unwrap().dock_screen, "main");
        activate(&mut s, "dock_edge", 2);
        assert_eq!(s.store.load().unwrap().dock_edge, "right");
        s.page = LAUNCHER;
        s.rebuild();
        assert!(!s.controls.iter().find(|c| c.id == "position").unwrap().enabled);
        s.config.dock = false;
        s.rebuild();
        assert!(s.controls.iter().find(|c| c.id == "position").unwrap().enabled);
        s.page = DOCK;
        s.rebuild();
        assert!(!s.controls.iter().find(|c| c.id == "dock_edge").unwrap().enabled);
        s.page = GENERAL;
        s.config.dock = true;
        s.rebuild();
        let i = s.controls.iter().position(|c| c.id == "hotkey").unwrap();
        s.focus_to(Some(i));
        s.editor.select_all();
        s.editor.insert("Ctrl");
        s.commit_text();
        assert!(s.error.is_some());
        assert_eq!(s.store.load().unwrap().hotkey, "Alt+Space");
        s.editor.select_all();
        s.editor.insert("Ctrl+Shift+F12");
        s.commit_text();
        assert!(s.error.is_none());
        assert_eq!(s.store.load().unwrap().hotkey, "Ctrl+Shift+F12");
        s.page = DOCK;
        s.rebuild();
        let i = s.controls.iter().position(|c| c.id == "dock_hotkey").unwrap();
        s.focus_to(Some(i));
        s.editor.select_all();
        s.editor.insert("Ctrl");
        s.commit_text();
        assert!(s.error.is_some());
        assert_eq!(s.store.load().unwrap().dock_hotkey, "");
        s.editor.select_all();
        s.editor.insert("Ctrl+Alt+D");
        s.commit_text();
        assert!(s.error.is_none());
        assert_eq!(s.store.load().unwrap().dock_hotkey, "Ctrl+Alt+D");
        s.editor.select_all();
        s.editor.insert("");
        s.commit_text();
        assert!(s.error.is_none());
        assert_eq!(s.store.load().unwrap().dock_hotkey, "");
        // The launcher's shortcut and Win+number keep their keys.
        s.editor.select_all();
        s.editor.insert("Ctrl+Shift+F12");
        s.text_changed();
        assert!(s.error.as_deref().is_some_and(|e| e.contains("launcher shortcut")));
        s.commit_text();
        assert_eq!(s.store.load().unwrap().dock_hotkey, "");
        s.config.win_number_keys = true;
        s.store.set("win_number_keys", true.into()).unwrap();
        s.editor.select_all();
        s.editor.insert("Win+2");
        s.commit_text();
        assert!(s.error.as_deref().is_some_and(|e| e.contains("dock app")));
        assert_eq!(s.store.load().unwrap().dock_hotkey, "");
        s.store.set("win_number_keys", false.into()).unwrap();
        s.editor.select_all();
        s.editor.insert("Win+2");
        s.commit_text();
        assert!(s.error.is_none());
        assert_eq!(s.store.load().unwrap().dock_hotkey, "Win+2");
        assert!(s.store.set("win_number_keys", true.into()).is_err());
        // And the launcher can't take the dock's.
        assert!(s.store.set("hotkey", "win+2".into()).is_err());
    }
    #[test]
    fn page_request_has_stable_bounded_wire_values() {
        for (page, name) in PAGES {
            assert_eq!(page_arg(&["--page".into(), name.to_uppercase()]), page);
            assert_eq!(settings_page(page), page);
        }
        assert_eq!(page_arg(&["--page".into(), "search".into()]), LAUNCHER);
        assert_eq!(page_arg(&["--welcome".into(), "--page".into(), "dock".into()]), WELCOME);
        assert_eq!(page_arg(&["--whats-new".into()]), WHATS_NEW);
        assert_eq!(page_arg(&["--page".into(), "unknown".into()]), 0);
        assert_eq!(page_arg(&["--page".into()]), 0);
    }
    fn wait_for_plugins(s: &mut Settings) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            s.plugin_store_done();
            if !matches!(s.plugin_store.browse, plugin_store::Browse::Loading)
                && s.plugin_store.editing.is_none()
                && !s.plugin_store.checking_updates
                && s.installed_plugins.is_some()
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "plugin worker did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn test_package(data: &std::path::Path, id: PluginId, name: &str, description: &str) -> Result<(), String> {
        let folder = data.join("plugins").join(id.as_str());
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        std::fs::write(folder.join("plugin.toml"), format!(
            "id = '{}'\napi = '{}'\nname = '{name}'\ndescription = '{description}'\nextension = 'tray-flyout'\npresentation = 'list'",
            id.as_str(), wisp_plugin_api::API,
        )).map_err(|error| error.to_string())
    }

    #[test]
    fn whats_new_retries_a_failed_add_and_enables_the_rest_of_the_queue() {
        use crate::plugins::store::Channel;
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.store.set("theme", "dark".into()).unwrap();
        s.plugin_store.backend.fetch = |_| {
            let offer = |id, name, channel| plugin_store::Offer {
                id: PluginId::parse(id).unwrap(),
                name,
                description: "",
                author: "Wisp",
                version: "1.0.0",
                channel,
                compatible: true,
                homepage: None,
                icon: None,
                preview: None,
            };
            Ok(plugin_store::Index::Fixture(vec![
                offer("focus-timer@wisp", "Focus Timer", Channel::Official),
                offer("media@wisp", "Media", Channel::Official),
                offer("notes@wisp", "Quick Notes", Channel::Unofficial),
            ]))
        };
        s.plugin_store.backend.install = |id, _, data| {
            if id.as_str() == "focus-timer@wisp" && !data.join("attempted").exists() {
                std::fs::write(data.join("attempted"), "").unwrap();
                return Err("First download failed".into());
            }
            test_package(data, id, "Plugin", "")
        };
        s.show_page(ABOUT);
        activate(&mut s, "whats-new", 1);
        wait_for_plugins(&mut s);
        let focus = "tour-plugin:focus-timer@wisp";
        let media = "tour-plugin:media@wisp";
        assert!(!plugin_control(&s, "tour-add").focusable());
        assert!(!s.controls.iter().any(|c| c.id == "tour-plugin:notes@wisp"));
        assert!(matches!(plugin_control(&s, focus).kind, Kind::Toggle(false)));
        s.tour.as_mut().unwrap().select_focus_timer();
        s.rebuild();
        assert!(matches!(plugin_control(&s, focus).kind, Kind::Toggle(true)));
        activate(&mut s, media, 1);
        activate(&mut s, "tour-add", 1);
        wait_for_plugins(&mut s);
        assert!(s.store.load().unwrap().plugins["media@wisp"]);
        assert!(matches!(&plugin_control(&s, focus).kind, Kind::Button(label) if label == "Try again"));
        assert!(matches!(&plugin_control(&s, media).kind, Kind::Button(label) if label == "Added"));
        assert!(!plugin_control(&s, media).focusable());
        activate(&mut s, focus, 1);
        wait_for_plugins(&mut s);
        assert!(s.store.load().unwrap().plugins["focus-timer@wisp"]);
        assert!(!s.tour_shows_plugins());
        activate(&mut s, "tour-next", 1);
        activate(&mut s, "tour-next", 1);
        assert!(s.tour.is_none());
        assert_eq!(s.page, ABOUT);
    }

    #[test]
    fn a_picture_that_fails_to_load_is_tried_again() {
        use crate::plugins::store::{Channel, IconSource};
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.plugin_store.backend.fetch = |_| {
            let offer = |id, name, hash| plugin_store::Offer {
                id: PluginId::parse(id).unwrap(),
                name,
                description: "",
                author: "Wisp",
                version: "0.1.0",
                channel: Channel::Official,
                compatible: true,
                homepage: None,
                icon: None,
                preview: Some(Box::leak(Box::new(IconSource {
                    url: name.into(),
                    sha256: [hash; 32],
                }))),
            };
            Ok(plugin_store::Index::Fixture(vec![
                offer("focus-timer@wisp", "Focus Timer", 1),
                offer("media@wisp", "Media", 2),
            ]))
        };
        // Media loads the third time, Focus Timer never does.
        s.plugin_store.backend.preview = |source, data| {
            let log = data.join("tries");
            let mut tries = std::fs::read_to_string(&log).unwrap_or_default();
            tries.push_str(&source.url[..1]);
            std::fs::write(log, &tries).unwrap();
            (tries.matches('M').count() == 3 && source.url == "Media").then(|| crate::indexer::IconPixels {
                width: 1,
                height: 1,
                bgra: vec![0; 4],
            })
        };
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        activate(&mut s, "plugins-discover", 1);
        let end = Instant::now() + Duration::from_secs(5);
        let tries = || std::fs::read_to_string(dir.path().join("tries")).unwrap_or_default();
        while tries().len() < 7 && Instant::now() < end {
            s.fetch_visible_plugin_art();
            std::thread::sleep(Duration::from_millis(5));
            s.plugin_store_done();
        }
        for _ in 0..20 {
            s.plugin_store_done();
            s.fetch_visible_plugin_art();
            std::thread::sleep(Duration::from_millis(5));
        }
        // They take turns, and one that never loads is given up.
        assert_eq!(tries(), "FMFMFMF");
        assert!(s.plugin_store.pictures.contains_key(&[2; 32]));
        assert!(!s.plugin_store.pictures.contains_key(&[1; 32]));
    }

    fn plugin_fixture(path: PathBuf) -> Settings {
        let mut s = fixture(path);
        s.plugin_store.backend = plugin_store::Backend {
            fetch: |_| plugin_store::fixture_index(),
            install: |id, _, data| {
                if id.as_str() == "weather@northwind" {
                    return Err("Download failed.".into());
                }
                test_package(data, id, "Color Picker", "Pick a color from the dock.")
            },
            uninstall: |id, data| {
                if id.as_str() == "color-picker@wisp" {
                    return Err("Package is in use.".into());
                }
                std::fs::remove_file(data.join("plugins").join(id.as_str()).join("plugin.toml"))
                    .map_err(|error| error.to_string())
            },
            ..Default::default()
        };
        s
    }

    fn plugin_control<'a>(s: &'a Settings, id: &str) -> &'a Control {
        s.controls
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("Missing {id}"))
    }

    #[test]
    fn store_search_leaves_installed_plugins_and_sidebar_search_independent() {
        let dir = tempfile::tempdir().unwrap();
        let id = PluginId::parse("media@wisp").unwrap();
        test_package(dir.path(), id, "Media", "Play media from the dock.").unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        activate(&mut s, "plugins-discover", 1);
        s.focus_to(s.controls.iter().position(|c| c.id == controls::STORE_SEARCH));
        for (query, listing) in [
            ("Color Picker", "color-picker@wisp"),
            ("color-picker@wisp", "color-picker@wisp"),
            ("active desktop", "workspace@wisp"),
            ("Northwind", "weather@northwind"),
        ] {
            s.active_editor().set_text(query);
            s.text_changed();
            assert_eq!(s.page, PLUGINS);
            assert!(s.filter.text().is_empty());
            assert_eq!(
                s.controls
                    .iter()
                    .filter_map(|c| c.id.strip_prefix("store-listing:"))
                    .collect::<Vec<_>>(),
                [listing],
            );
        }
        s.active_editor().set_text("no matching package");
        s.text_changed();
        assert_eq!(plugin_control(&s, "store-empty").label, "No plugins match.");
        s.key(VK_ESCAPE.0);
        assert!(s.store_query.text().is_empty());
        assert!(plugin_control(&s, "store-listing:color-picker@wisp").official);

        s.active_editor().set_text("Color Picker");
        s.text_changed();
        s.focus_to(Some(0));
        s.active_editor().set_text("Media");
        s.text_changed();
        assert!(s.controls.iter().all(|c| c.id != controls::STORE_SEARCH));
        assert!(plugin_control(&s, "plugin:media@wisp").focusable());
        assert!(plugin_control(&s, "plugin:media@wisp").official);
        s.key(VK_ESCAPE.0);
        assert_eq!(s.store_query.text(), "Color Picker");
        assert!(s.controls.iter().all(|c| c.id != "store-listing:media@wisp"));
    }

    #[test]
    fn official_badges_use_the_listing_channel_and_installed_id() {
        use crate::plugins::store::Channel;
        use plugin_store::{Browse, Index, Offer};

        let dir = tempfile::tempdir().unwrap();
        let official = PluginId::parse("media@wisp").unwrap();
        let unofficial = PluginId::parse("weather@northwind").unwrap();
        test_package(dir.path(), official, "Media", "").unwrap();
        test_package(dir.path(), unofficial, "Weather", "").unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        let offer = |id, name, channel| Offer {
            id,
            name,
            description: "Description",
            author: "Example",
            version: "0.1.1",
            channel,
            compatible: true,
            homepage: None,
            icon: None,
            preview: None,
        };
        // Cross the channels and ID suffixes so each source is tested independently.
        let listings = Browse::Ready(Index::Fixture(vec![
            offer(official, "Media", Channel::Unofficial),
            offer(unofficial, "Weather", Channel::Official),
        ]));
        s.plugin_store.browse = Browse::Loading;
        s.layout_rows();
        assert!(plugin_control(&s, "plugin-open:media@wisp").badge_rect.is_some());
        assert!(plugin_control(&s, "plugin-open:weather@northwind").badge_rect.is_none());
        s.plugin_store.browse = listings;
        activate(&mut s, "plugins-discover", 1);
        let media = plugin_control(&s, "store-listing:media@wisp");
        assert!(media.badge_rect.is_none());
        assert!(matches!(&media.kind, Kind::PluginEntry(entry) if entry.author.as_deref() == Some("Example")));
        let weather = plugin_control(&s, "store-listing:weather@northwind");
        let badge = weather.badge_rect.unwrap();
        assert!(badge.left > weather.rect.left && badge.right < weather.rect.right);
        assert_eq!(weather.tooltip().unwrap().0, "Official plugin");
    }

    #[test]
    fn tooltips_wait_for_the_pointer_and_dismiss_on_move_scroll_or_key() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let id = PluginId::parse("media@wisp").unwrap();
        test_package(dir.path(), id, "Media", "Media controls.").unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        let point = |x: f32, y: f32| LPARAM(((y as isize) << 16) | (x as isize));
        activate(&mut s, "plugin-open:media@wisp", 1);
        let remove = plugin_control(&s, "plugins-back").rect;
        let on_remove = point(remove.left + 5., remove.top + 5.);
        assert_eq!(s.controls[s.hit(on_remove).unwrap()].id, "plugins-back");
        let next_point = point(remove.left + 6., remove.top + 5.);
        let off = point(1., 1.);
        let now = Instant::now();
        let dwell = Duration::from_millis(500);
        let motion = Duration::from_millis(200);
        assert!(!s.hover_tooltip(on_remove, now));
        assert!(matches!(s.tooltip, tooltip::Tooltip::Waiting { .. }));
        s.hover_tooltip(next_point, now + motion);
        assert!(!s.show_hover_tooltip(now + dwell));
        assert!(s.show_hover_tooltip(now + motion + dwell));
        assert_eq!(s.visible_tooltip().unwrap().0, "Back to plugins");
        assert!(s.hover_tooltip(off, now + motion + dwell));
        assert!(s.visible_tooltip().is_none());

        let badge = plugin_control(&s, "plugin-hero:media@wisp").badge_rect.unwrap();
        let on_badge = point(badge.left + 5., badge.top + 5.);
        assert!(s.hit(on_badge).is_none());
        s.hover_tooltip(on_badge, now);
        assert!(s.show_hover_tooltip(now + dwell));
        assert_eq!(s.visible_tooltip().unwrap().0, "Official plugin");
        s.scroll_wheel(-120);
        assert!(s.visible_tooltip().is_none());
        s.scroll_wheel(120);

        s.focus_to(s.controls.iter().position(|c| c.id == format!("nav:{ABOUT}")));
        s.key(VK_TAB.0);
        assert_eq!(s.visible_tooltip().unwrap().0, "Back to plugins");
        activate(&mut s, "store-remove:media@wisp", 1);
        assert!(s.visible_tooltip().is_none());
        assert_eq!(plugin_control(&s, "store-prompt:media@wisp").label, "Remove Media?");
        assert!(matches!(
            plugin_control(&s, "store-confirm:media@wisp").kind,
            Kind::PluginButton {
                label: "Remove",
                destructive: true,
                ..
            }
        ));
    }

    #[test]
    fn plugin_store_searches_both_sections_and_installs_enabled_packages() {
        let dir = tempfile::tempdir().unwrap();
        let id = PluginId::parse("media@wisp").unwrap();
        test_package(dir.path(), id, "Media", "With controls in the dock.").unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.config = s.store.set_plugin("color-picker@wisp", true).unwrap();
        s.show_page(PLUGINS);
        assert!(matches!(s.plugin_store.browse, plugin_store::Browse::Loading));
        wait_for_plugins(&mut s);

        assert!(matches!(
            plugin_control(&s, "plugin:media@wisp").kind,
            Kind::Toggle(false)
        ));
        activate(&mut s, "plugins-discover", 1);
        assert!(matches!(&plugin_control(&s, "store-listing:media@wisp").kind,
            Kind::PluginEntry(entry) if entry.state == "Added"));
        assert!(matches!(&plugin_control(&s, "store-listing:workspace@wisp").kind,
            Kind::PluginEntry(entry) if entry.status == "Needs a different Wisp version"));
        assert!(!s.controls.iter().any(|c| c.id == "store-install:workspace@wisp"));
        activate(&mut s, "store-listing:media@wisp", 1);
        assert!(plugin_control(&s, "store-homepage:media@wisp").focusable());
        activate(&mut s, "plugins-back", 1);
        activate(&mut s, "plugins-yours", 1);
        assert_eq!(
            plugin_control(&s, "plugin-open:media@wisp")
                .plugin_tile
                .as_ref()
                .unwrap()
                .letter,
            "M"
        );

        s.filter.set_text("Media");
        s.filter_changed();
        assert!(s.controls.iter().any(|c| c.id == "plugin:media@wisp"));
        assert!(!s.controls.iter().any(|c| c.id == "store-listing:media@wisp"));
        assert!(
            !s.controls
                .iter()
                .any(|c| c.id == "store-listing:workspace@wisp" || c.id == "plugin:color-picker@wisp")
        );
        s.show_page(GENERAL);
        s.filter.set_text("Weather");
        s.filter_changed();
        assert!(matches!(
            plugin_control(&s, "store-listing:weather@northwind").kind,
            Kind::PluginEntry(_)
        ));

        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        activate(&mut s, "plugins-discover", 1);
        activate(&mut s, "store-install:color-picker@wisp", 1);
        assert!(matches!(&plugin_control(&s, "store-listing:color-picker@wisp").kind,
            Kind::PluginEntry(entry) if entry.state == "Installing…"));
        wait_for_plugins(&mut s);
        assert!(s.store.load().unwrap().plugins["color-picker@wisp"]);
        assert!(matches!(&plugin_control(&s, "store-listing:color-picker@wisp").kind,
            Kind::PluginEntry(entry) if entry.state == "Added"));
        activate(&mut s, "store-listing:color-picker@wisp", 1);
        assert!(matches!(
            plugin_control(&s, "plugin:color-picker@wisp").kind,
            Kind::Toggle(true)
        ));
        activate(&mut s, "store-remove:color-picker@wisp", 1);
        s.key(VK_RETURN.0);
        wait_for_plugins(&mut s);
        assert!(matches!(&plugin_control(&s, "plugin-hero:color-picker@wisp").kind,
            Kind::PluginEntry(entry) if entry.status == "Package is in use."));
    }

    #[test]
    fn plugin_details_show_installed_and_listed_versions() {
        let dir = tempfile::tempdir().unwrap();
        let id = PluginId::parse("media@wisp").unwrap();
        test_package(dir.path(), id, "Media", "Dock controls.").unwrap();
        let manifest = dir.path().join("plugins/media@wisp/plugin.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, format!("{text}\nversion = '0.2.0'\n")).unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        activate(&mut s, "plugin-open:media@wisp", 1);
        assert_eq!(plugin_control(&s, "plugin-hero:media@wisp").hint, "Wisp · 0.2.0");
        activate(&mut s, "plugins-back", 1);
        activate(&mut s, "plugins-discover", 1);
        activate(&mut s, "store-listing:color-picker@wisp", 1);
        assert_eq!(plugin_control(&s, "plugin-hero:color-picker@wisp").hint, "Wisp · 0.1.1");
    }

    #[test]
    fn installing_a_package_without_a_config_key_enables_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        assert!(!s.store.load().unwrap().plugins.contains_key("color-picker@wisp"));

        activate(&mut s, "store-install:color-picker@wisp", 1);
        wait_for_plugins(&mut s);
        assert!(s.store.load().unwrap().plugins["color-picker@wisp"]);
        // The first install must not move the user to the other tab.
        assert!(plugin_control(&s, "plugins-discover").selected);
        activate(&mut s, "plugins-yours", 1);
        assert!(matches!(
            plugin_control(&s, "plugin:color-picker@wisp").kind,
            Kind::Toggle(true)
        ));
    }

    #[test]
    fn removing_prompts_and_deletes_only_the_selected_plugin_config() {
        let dir = tempfile::tempdir().unwrap();
        let id = PluginId::parse("media@wisp").unwrap();
        test_package(dir.path(), id, "Media", "").unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        std::fs::write(
            &s.store.path,
            r#"
[plugin-settings."media@wisp"]
show = false
[plugin-settings."other@wisp"]
show = true
"#,
        )
        .unwrap();
        s.store.set_plugin("other@wisp", false).unwrap();
        s.config = s.store.set_plugin(id.as_str(), true).unwrap();
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        activate(&mut s, "plugin-open:media@wisp", 1);

        activate(&mut s, "store-remove:media@wisp", 1);
        assert_eq!(s.controls[s.focus.unwrap()].id, "store-confirm:media@wisp");
        s.key(VK_ESCAPE.0);
        assert_eq!(s.controls[s.focus.unwrap()].id, "store-remove:media@wisp");
        activate(&mut s, "store-remove:media@wisp", 1);
        activate(&mut s, "store-cancel:media@wisp", 1);
        assert!(s.plugin_store.confirmation.is_none());

        activate(&mut s, "store-remove:media@wisp", 1);
        let deadline = s.plugin_store.confirmation.unwrap().deadline;
        assert!(!s.expire_plugin_prompt(deadline - std::time::Duration::from_millis(1)));
        assert!(s.expire_plugin_prompt(deadline));
        assert!(s.store.load().unwrap().plugins[id.as_str()]);

        activate(&mut s, "store-remove:media@wisp", 1);
        s.key(VK_RETURN.0);
        assert!(matches!(&plugin_control(&s, "plugin-hero:media@wisp").kind,
            Kind::PluginEntry(entry) if entry.state == "Removing…"));
        wait_for_plugins(&mut s);
        assert!(!s.controls.iter().any(|c| c.id == "plugin:media@wisp"));
        assert!(plugin_control(&s, "store-install:media@wisp").focusable());
        let config = s.store.load().unwrap();
        assert!(!config.plugins.contains_key(id.as_str()));
        assert!(!config.plugins["other@wisp"]);
        assert!(!config.plugin_settings.contains_key(id.as_str()));
        assert!(config.plugin_settings.contains_key("other@wisp"));
    }

    #[test]
    fn unofficial_install_prompts_and_surfaces_download_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        activate(&mut s, "store-install:weather@northwind", 1);
        assert_eq!(
            plugin_control(&s, "store-prompt:weather@northwind").label,
            "Add Weather by Northwind?"
        );
        s.key(VK_ESCAPE.0);
        assert!(s.plugin_store.editing.is_none());
        activate(&mut s, "store-install:weather@northwind", 1);
        s.key(VK_RETURN.0);
        assert!(s.plugin_store.confirmation.is_none());
        wait_for_plugins(&mut s);
        assert!(matches!(&plugin_control(&s, "store-listing:weather@northwind").kind,
            Kind::PluginEntry(entry) if entry.status == "Download failed."));
        assert!(plugin_control(&s, "store-install:weather@northwind").focusable());
    }

    fn update_fixture(data: &std::path::Path, outdated: &[&str], current: &[&str]) -> Settings {
        for id in outdated.iter().chain(current) {
            let plugin = PluginId::parse(id).unwrap();
            test_package(data, plugin, id, "Description").unwrap();
            if outdated.contains(id) {
                std::fs::write(data.join("plugins").join(id).join("old.dat"), b"old").unwrap();
            }
        }
        let mut s = plugin_fixture(data.join("config.toml"));
        s.plugin_store.backend.outdated =
            |id, _, data| Ok(data.join("plugins").join(id.as_str()).join("old.dat").is_file());
        s.plugin_store.backend.update = |id, _, data| {
            if id.as_str() == "weather@northwind" {
                return Err("Update download failed.".into());
            }
            let file = data.join("update-order.txt");
            let mut order = std::fs::read_to_string(&file).unwrap_or_default();
            order.push_str(id.as_str());
            order.push('\n');
            std::fs::write(file, order).map_err(|error| error.to_string())?;
            std::fs::remove_file(data.join("plugins").join(id.as_str()).join("old.dat"))
                .map_err(|error| error.to_string())
        };
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        s
    }

    #[test]
    fn update_buttons_only_appear_for_outdated_compatible_packages() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = update_fixture(dir.path(), &["media@wisp", "workspace@wisp"], &["color-picker@wisp"]);
        assert!(plugin_control(&s, "store-update:media@wisp").focusable());
        for id in ["color-picker@wisp", "workspace@wisp", "weather@northwind"] {
            assert!(
                !s.controls
                    .iter()
                    .any(|c| c.id == format!("store-update:{id}") || c.id == format!("browse-update:{id}"))
            );
        }
        activate(&mut s, "plugins-discover", 1);
        activate(&mut s, "browse-update:media@wisp", 1);
        assert!(matches!(&plugin_control(&s, "store-listing:media@wisp").kind,
            Kind::PluginEntry(entry) if entry.state == "Updating…"));
        wait_for_plugins(&mut s);
        assert!(
            !s.controls
                .iter()
                .any(|c| c.id == "store-update-all" || c.id == "browse-update:media@wisp")
        );
        assert!(matches!(&plugin_control(&s, "store-listing:media@wisp").kind,
            Kind::PluginEntry(entry) if entry.state == "Added"));
    }

    #[test]
    fn update_all_runs_in_order_and_pauses_for_an_unofficial_update() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = update_fixture(
            dir.path(),
            &["media@wisp", "color-picker@wisp", "weather@northwind"],
            &[],
        );
        activate(&mut s, "store-update-all", 1);
        assert!(matches!(&plugin_control(&s, "plugin-open:color-picker@wisp").kind,
            Kind::PluginEntry(entry) if entry.status == "Updating…"));
        assert!(!plugin_control(&s, "store-update:media@wisp").focusable());
        wait_for_plugins(&mut s);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("update-order.txt")).unwrap(),
            "color-picker@wisp\nmedia@wisp\n"
        );
        assert_eq!(
            plugin_control(&s, "store-prompt:weather@northwind").label,
            "Update weather@northwind by Northwind?"
        );
        s.key(VK_ESCAPE.0);
        assert!(s.plugin_store.editing.is_none());
        activate(&mut s, "store-update:weather@northwind", 1);
        assert!(plugin_control(&s, "plugin:weather@northwind").focusable());
        s.key(VK_RETURN.0);
        wait_for_plugins(&mut s);
        assert!(matches!(&plugin_control(&s, "plugin-open:weather@northwind").kind,
            Kind::PluginEntry(entry) if entry.status == "Update download failed."));
        activate(&mut s, "store-update:weather@northwind", 1);
        assert!(s.plugin_store.confirmation.is_none());
        assert!(matches!(&plugin_control(&s, "plugin-open:weather@northwind").kind,
            Kind::PluginEntry(entry) if entry.status.ends_with("Updating…")));
        wait_for_plugins(&mut s);
        s.show_page(GENERAL);
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        activate(&mut s, "store-update:weather@northwind", 1);
        assert!(s.plugin_store.confirmation.is_some());
    }

    #[test]
    fn failed_browse_load_retries_and_fetches_again_on_the_next_visit() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.plugin_store.backend.fetch = |_| Err("Offline".into());
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        assert!(plugin_control(&s, "store-retry").focusable());
        s.plugin_store.backend.fetch = |_| plugin_store::fixture_index();
        s.rebuild();
        assert!(matches!(s.plugin_store.browse, plugin_store::Browse::Failed));
        activate(&mut s, "store-retry", 1);
        wait_for_plugins(&mut s);
        assert!(plugin_control(&s, "store-install:color-picker@wisp").focusable());
        s.show_page(GENERAL);
        s.show_page(PLUGINS);
        assert!(matches!(s.plugin_store.browse, plugin_store::Browse::Loading));
        wait_for_plugins(&mut s);
    }

    #[test]
    fn plugin_settings_save_reset_and_appear_in_sidebar_search() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("plugins/labelled-icons@wisp");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("plugin.toml"),
            include_str!("../tests/fixtures/plugins/labelled-icons@wisp/plugin.toml"),
        )
        .unwrap();
        let mut s = plugin_fixture(dir.path().join("config.toml"));
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        let setting = "plugin-setting:labelled-icons@wisp:max-width";
        let reset = "plugin-reset:labelled-icons@wisp";
        assert!(matches!(
            plugin_control(&s, "plugin:labelled-icons@wisp").kind,
            Kind::Toggle(false)
        ));
        assert!(!s.controls.iter().any(|c| c.id == setting));
        activate(&mut s, "plugin-open:labelled-icons@wisp", 1);
        assert!(matches!(
            plugin_control(&s, setting).kind,
            Kind::Slider { value: 160, .. }
        ));
        let slider = s.controls.iter().position(|c| c.id == setting).unwrap();
        s.focus_to(Some(slider));
        activate(&mut s, setting, 1);
        s.flush_slider();
        s.focus_to(s.controls.iter().position(|c| c.id == "plugins-back"));
        assert!(s.error.is_none());
        assert!(plugin_control(&s, reset).focusable());
        assert_eq!(
            s.store.load().unwrap().plugin_settings["labelled-icons@wisp"]["max-width"],
            plugin_settings::Value::Number(162),
        );
        activate(&mut s, reset, 1);
        assert!(!s.controls.iter().any(|c| c.id == reset));
        assert!(matches!(
            plugin_control(&s, setting).kind,
            Kind::Slider { value: 160, .. }
        ));
        s.show_page(GENERAL);
        s.filter.set_text("widest button");
        s.filter_changed();
        assert!(plugin_control(&s, setting).focusable());
    }

    #[test]
    fn plugin_search_loads_packages_and_switches_save_to_config() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("plugins/tray@wisp");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("plugin.toml"),
            "id = 'tray@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\nname = 'Tray List'\ndescription = 'Label hidden tray icons'",
        )
        .unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        assert!(s.installed_plugins.is_none());
        s.filter.insert("hidden tray");
        s.filter_changed();
        wait_for_plugins(&mut s);
        let plugin = s.controls.iter().find(|c| c.id == "plugin:tray@wisp").unwrap();
        assert!(matches!(plugin.kind, Kind::Toggle(false)));
        activate(&mut s, "plugin:tray@wisp", 1);
        assert!(s.store.load().unwrap().plugins["tray@wisp"]);
        s.show_page(PLUGINS);
        wait_for_plugins(&mut s);
        let plugin = s.controls.iter().find(|c| c.id == "plugin:tray@wisp").unwrap();
        assert!(matches!(plugin.kind, Kind::Toggle(true)));
        s.filter.insert("open plugins folder");
        s.filter_changed();
        assert!(s.controls.iter().any(|c| c.id == "open-plugins" && c.focusable()));
    }

    #[test]
    fn filtering_finds_labels_hints_and_groups_and_keeps_results_editable() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        s.focus_to(Some(0));
        s.filter.set_text("  QuItS  ");
        s.text_changed();
        assert_eq!(s.focus, Some(0));
        assert!(s.controls.iter().any(|c| c.id == "group:page" && c.label == "dock"));
        activate(&mut s, "hide_taskbar", 1);
        assert!(!s.store.load().unwrap().hide_taskbar);
        s.filter.set_text("FiLeS");
        s.text_changed();
        assert!(s.controls.iter().any(|c| c.id == "file_search"));
        assert!(s.controls.iter().any(|c| c.id == "add-folder"));
        assert!(!s.controls.iter().any(|c| c.id == "max_results"));
        // Update status lives on two pages but shows once in results.
        s.filter.set_text("update");
        s.text_changed();
        assert_eq!(s.controls.iter().filter(|c| c.id == "update-action").count(), 1);
        s.filter.set_text("SHORTCUT");
        s.text_changed();
        assert!(s.controls.iter().any(|c| c.id == "record"));
        s.key(VK_ESCAPE.0);
        assert!(s.filter.text().is_empty());
        assert_eq!(s.focus, Some(0));
    }
    #[test]
    fn maintenance_actions_have_one_home_and_dock_controls_follow_the_dock_switch() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = fixture(dir.path().join("config.toml"));
        for (id, homes) in [
            ("open-config", &[GENERAL][..]),
            ("check_for_updates", &[GENERAL]),
            ("update-action", &[GENERAL, ABOUT]),
        ] {
            assert_eq!(
                s.catalog
                    .iter()
                    .enumerate()
                    .filter(|(_, rows)| rows.iter().any(|c| c.id == id))
                    .map(|(i, _)| PAGES[i].0)
                    .collect::<Vec<_>>(),
                homes,
            );
        }
        s.page = DOCK;
        s.rebuild();
        activate(&mut s, "dock", 1);
        for id in ["dock_edge", "dock_screen", "window_list", "status:sound"] {
            assert!(!s.controls.iter().find(|c| c.id == id).unwrap().enabled);
        }
        assert!(s.controls.iter().find(|c| c.id == "hide_taskbar").unwrap().enabled);
        s.page = APPEARANCE;
        s.rebuild();
        for id in ["dock_icon_size", "dock_margin", "preset", "picker"] {
            assert!(!s.controls.iter().find(|c| c.id == id).unwrap().enabled);
        }
    }
}

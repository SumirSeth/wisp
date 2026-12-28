//! Whether an app covers the dock's screen. A fullscreen app in front keeps
//! the dock hidden, so the dock samples the foreground window when it
//! changes or moves.

use super::*;

/// The dock's screen: the chosen one, even before the hidden dock first moves
/// there, or the one its window is on.
fn dock_monitor(dock: HWND) -> HMONITOR {
    match fixed_screen() {
        Some(bounds) => unsafe { MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST) },
        None => unsafe { MonitorFromWindow(dock, MONITOR_DEFAULTTONEAREST) },
    }
}

/// Whether the foreground window covered the dock's screen when it last
/// moved or took the foreground.
pub(super) fn fullscreen_foreground() -> bool {
    FOREGROUND_FULLSCREEN.with(Cell::get)
}

thread_local! {
    static LAST_FULLSCREEN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

pub(super) fn is_fullscreen_on_monitor(monitor: HMONITOR, dock: HWND) -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    let previous = LAST_FULLSCREEN.with(Cell::get);
    fullscreen_window_on_monitor(monitor, dock, hwnd, previous == hwnd)
}

/// A startup window waits for fullscreen on any monitor.
pub(crate) fn blocks_startup_window() -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    is_switcher(hwnd)
        || fullscreen_window_on_monitor(monitor, HWND::default(), hwnd, LAST_FULLSCREEN.with(Cell::get) == hwnd)
        || monitor_info(monitor).is_some_and(|info| edge_blocked_by_fullscreen(info.rcMonitor))
}

pub(super) fn sample_fullscreen_foreground(dock: HWND) -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    if is_switcher(hwnd) {
        return fullscreen_foreground();
    }
    let previous = LAST_FULLSCREEN.with(Cell::get);
    let fullscreen = fullscreen_window(dock, hwnd, previous == hwnd);
    LAST_FULLSCREEN.with(|cell| cell.set(if fullscreen { hwnd } else { HWND::default() }));
    fullscreen
}

/// Called only when the pointer requests an edge reveal.
pub(super) fn edge_blocked_by_fullscreen(screen: RECT) -> bool {
    use windows::Win32::UI::Shell::{
        QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if hwnd.is_invalid() || pid == std::process::id() || IsIconic(hwnd).as_bool() {
            return false;
        }
        if is_shell_surface(hwnd) {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let on_screen =
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == MonitorFromRect(&screen, MONITOR_DEFAULTTONEAREST);
        // QUNS_BUSY also fires for windows that merely cover the screen, so
        // only the exclusive states count.
        let exclusive = on_screen
            && SHQueryUserNotificationState()
                .is_ok_and(|state| matches!(state, QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE));
        logic::blocks_edge_reveal(rect, screen, IsZoomed(hwnd).as_bool(), exclusive)
    }
}

/// Whether `hwnd` is the desktop or a taskbar: they cover a screen without
/// being an app in front of the dock.
pub(super) fn is_shell_surface(hwnd: HWND) -> bool {
    has_class(hwnd, &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"])
}

/// Whether `hwnd` is Task View, Alt+Tab or a desktop swipe. They cover the
/// screen only until the user has chosen, so the dock stays as it was.
pub(super) fn is_switcher(hwnd: HWND) -> bool {
    has_class(hwnd, &["XamlExplorerHostIslandWindow", "ForegroundStaging"])
}

fn has_class(hwnd: HWND, names: &[&str]) -> bool {
    let mut class = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    let class = &class[..len];
    names.iter().any(|name| name.encode_utf16().eq(class.iter().copied()))
}

fn fullscreen_window(dock: HWND, hwnd: HWND, was_fullscreen: bool) -> bool {
    fullscreen_window_on_monitor(dock_monitor(dock), dock, hwnd, was_fullscreen)
}

fn fullscreen_window_on_monitor(monitor: HMONITOR, dock: HWND, hwnd: HWND, was_fullscreen: bool) -> bool {
    unsafe {
        if hwnd.is_invalid()
            || hwnd == dock
            || IsIconic(hwnd).as_bool()
            || MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) != monitor
        {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        if is_shell_surface(hwnd) {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let Some(info) = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) else {
            return false;
        };
        logic::covers_screen(
            rect,
            info.rcMonitor,
            info.rcWork,
            IsZoomed(hwnd).as_bool(),
            was_fullscreen,
        )
    }
}

/// Follows the foreground app's window moves: a video that goes fullscreen
/// (F11) moves its window without a foreground change.
pub(super) fn track_foreground() {
    moves::follow();
    let target = EVENT_TARGET.with(Cell::get);
    if !target.is_invalid() {
        FOREGROUND_FULLSCREEN.with(|cell| cell.set(sample_fullscreen_foreground(target)));
    }
}

pub(super) fn untrack_foreground() {
    FOREGROUND_FULLSCREEN.set(false);
    LAST_FULLSCREEN.set(HWND::default());
    moves::stop();
}

/// Refreshes the dock only when the foreground window starts or stops
/// covering its screen, not on every move of it.
pub(super) fn foreground_moved(hwnd: HWND) {
    if hwnd != unsafe { GetForegroundWindow() } {
        return;
    }
    super::schedule_strip();
    let target = EVENT_TARGET.with(Cell::get);
    if target.is_invalid() {
        return;
    }
    let fullscreen = sample_fullscreen_foreground(target);
    if FOREGROUND_FULLSCREEN.with(|cell| cell.replace(fullscreen)) != fullscreen {
        unsafe {
            let _ = PostMessageW(Some(target), WM_REFRESH, WPARAM(REFRESH_WINDOWS), LPARAM(0));
        }
    }
}

//! One listener per program for window moves. Windows reports the pointer
//! through the same event as moves and credits it to the program under it, so
//! only the program in front and the ones with a window near the dock are
//! followed, each once. Any other move catches up on the next global event.

use super::*;

thread_local! {
    static HOOKS: RefCell<Vec<(u32, HWINEVENTHOOK)>> = const { RefCell::new(Vec::new()) };
}

/// Follows the programs in front and near the dock now, and only those.
pub(super) fn follow() {
    let mut programs = Vec::new();
    let mut add = |hwnd: HWND| {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid != 0 && pid != std::process::id() && !programs.contains(&pid) {
            programs.push(pid);
        }
    };
    add(unsafe { GetForegroundWindow() });
    if GLASS_BOUNDS.get().is_some() {
        NEAR_DOCK.with_borrow(|near| {
            for (hwnd, _) in near {
                let hwnd = HWND(*hwnd as _);
                // The desktop and the taskbar are always near and never move.
                if !is_shell_surface(hwnd) && !cloaked(hwnd) {
                    add(hwnd);
                }
            }
        });
    }
    HOOKS.with_borrow_mut(|hooks| {
        hooks.retain(|(pid, hook)| {
            let keep = programs.contains(pid);
            if !keep {
                unsafe {
                    let _ = UnhookWinEvent(*hook);
                }
            }
            keep
        });
        for pid in programs {
            if hooks.iter().any(|(hooked, _)| *hooked == pid) {
                continue;
            }
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(moved),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if !hook.is_invalid() {
                hooks.push((pid, hook));
            }
        }
    });
}

pub(super) fn stop() {
    for (_, hook) in HOOKS.take() {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
}

/// Whether the shell hides `hwnd`, as it does on other virtual desktops.
fn cloaked(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut cloaked = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
    }
    cloaked != 0
}

unsafe extern "system" fn moved(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    let _span = crate::util::perf::Span::new("window_moved");
    if object != OBJID_WINDOW.0 || child != 0 || hwnd.is_invalid() {
        return;
    }
    nearby_moved(hwnd);
    fullscreen::foreground_moved(hwnd);
    dodge::moved(hwnd);
}

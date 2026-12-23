//! Window overlap checks run after window events, never from the pointer poll.
use crate::messages::WM_DOCK_DODGE;
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Accessibility::*,
            Shell::{IVirtualDesktopManager, VirtualDesktopManager},
            WindowsAndMessaging::*,
        },
    },
    core::BOOL,
};
thread_local! {
    static TARGET: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static FOREGROUND_HOOK: Cell<(HWINEVENTHOOK, u32)> = const { Cell::new((HWINEVENTHOOK(std::ptr::null_mut()), 0)) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
    /// Windows hidden by the shell within the last `SWITCH`.
    static CLOAKED: RefCell<Vec<(HWND, Instant)>> = const { RefCell::new(Vec::new()) };
}
/// How long Windows animates a virtual desktop switch. A dock that slides in
/// meanwhile is seen only once it is already in place.
const SWITCH: Duration = Duration::from_millis(400);
pub fn ready() {
    PENDING.set(false);
}
pub struct Watch {
    hooks: Vec<HWINEVENTHOOK>,
    desktop: Option<IVirtualDesktopManager>,
}
impl Watch {
    pub fn new(target: HWND) -> Self {
        TARGET.set(target);
        ready();
        let mut hooks = Vec::new();
        for (first, last) in [
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ] {
            let hook = unsafe {
                SetWinEventHook(
                    first,
                    last,
                    None,
                    Some(changed),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if !hook.is_invalid() {
                hooks.push(hook);
            }
        }
        track_foreground();
        let desktop = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER) }.ok();
        Self { hooks, desktop }
    }
    /// The time left until a virtual desktop switch has settled, if one runs.
    /// A switch hides the windows of the desktop it leaves; an app that closes
    /// or hides its own window doesn't move it to another desktop.
    pub fn switching(&self) -> Option<Duration> {
        let desktop = self.desktop.as_ref()?;
        CLOAKED.with_borrow_mut(|cloaked| {
            cloaked.retain(|(_, at)| at.elapsed() < SWITCH);
            let left = cloaked.iter().rev().find(|(hwnd, _)| unsafe {
                desktop
                    .IsWindowOnCurrentVirtualDesktop(*hwnd)
                    .is_ok_and(|current| !current.as_bool())
            });
            left.and_then(|(_, at)| SWITCH.checked_sub(at.elapsed()))
        })
    }
    pub fn overlaps(&self, rect: RECT) -> bool {
        let mut check = Check {
            rect,
            desktop: self.desktop.as_ref(),
            found: false,
        };
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&raw mut check as isize));
        }
        check.found
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        TARGET.set(HWND::default());
        ready();
        let (hook, _) = FOREGROUND_HOOK.replace((HWINEVENTHOOK::default(), 0));
        if !hook.is_invalid() {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
        for hook in self.hooks.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
    }
}
/// Follow moves in the active process without subscribing to every process's
/// cursor and caret events. Background moves catch up on the next global event.
fn track_foreground() {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        let pid = if pid == std::process::id() { 0 } else { pid };
        let (hook, hooked) = FOREGROUND_HOOK.get();
        if pid != hooked || hook.is_invalid() != (pid == 0) {
            if !hook.is_invalid() {
                let _ = UnhookWinEvent(hook);
            }
            let hook = if pid == 0 {
                HWINEVENTHOOK::default()
            } else {
                SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(changed),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            FOREGROUND_HOOK.set((hook, pid));
        }
    }
}
unsafe extern "system" fn changed(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    let target = TARGET.get();
    if target.is_invalid() {
        return;
    }
    if event == EVENT_SYSTEM_FOREGROUND {
        track_foreground();
    }
    if event >= EVENT_OBJECT_CREATE
        && (object != OBJID_WINDOW.0
            || child != 0
            || event != EVENT_OBJECT_DESTROY && unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd)
    {
        return;
    }
    if event == EVENT_OBJECT_CLOAKED {
        CLOAKED.with_borrow_mut(|cloaked| {
            cloaked.retain(|(_, at)| at.elapsed() < SWITCH);
            cloaked.push((hwnd, Instant::now()));
        });
    }
    if !PENDING.replace(true) {
        unsafe {
            let _ = PostMessageW(Some(target), WM_DOCK_DODGE, WPARAM(0), LPARAM(0));
        }
    }
}
struct Check<'a> {
    rect: RECT,
    desktop: Option<&'a IVirtualDesktopManager>,
    found: bool,
}
unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
    unsafe {
        let check = &mut *(data.0 as *mut Check<'_>);
        if !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
        {
            return true.into();
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            return true.into();
        }
        if super::is_shell_surface(hwnd) {
            return true.into();
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        if cloaked != 0
            || check.desktop.is_some_and(|desktop| {
                desktop
                    .IsWindowOnCurrentVirtualDesktop(hwnd)
                    .is_ok_and(|current| !current.as_bool())
            })
        {
            return true.into();
        }
        let mut rect = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(hwnd, &mut rect).is_err()
        {
            return true.into();
        }
        check.found = intersects(check.rect, rect);
        (!check.found).into()
    }
}
fn intersects(a: RECT, b: RECT) -> bool {
    a.left < a.right
        && a.top < a.bottom
        && b.left < b.right
        && b.top < b.bottom
        && a.left < b.right
        && b.left < a.right
        && a.top < b.bottom
        && b.top < a.bottom
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_dock_keeps_the_notification_that_rearms_the_watcher() {
        let target = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();
        TARGET.set(target);
        ready();
        let move_ended = || unsafe {
            changed(HWINEVENTHOOK::default(), EVENT_SYSTEM_MOVESIZEEND, target, 0, 0, 0, 0);
        };
        let mut message = MSG::default();
        let mut posted =
            || unsafe { PeekMessageW(&mut message, Some(target), WM_DOCK_DODGE, WM_DOCK_DODGE, PM_REMOVE).as_bool() };

        move_ended();
        let first = posted();
        // A busy dock can only acknowledge this event if it queues it for later.
        if super::super::retain_message(WM_DOCK_DODGE) {
            ready();
        }
        move_ended();
        let second = posted();

        TARGET.set(HWND::default());
        ready();
        unsafe { DestroyWindow(target) }.unwrap();
        assert!(first);
        assert!(
            second,
            "dropping the first notification stopped subsequent overlap checks"
        );
    }

    #[test]
    fn overlap_requires_area_and_works_on_negative_monitor_coordinates() {
        let dock = RECT {
            left: -900,
            top: 900,
            right: -100,
            bottom: 950,
        };
        assert!(intersects(
            dock,
            RECT {
                left: -400,
                top: 100,
                right: 0,
                bottom: 920
            }
        ));
        assert!(!intersects(
            dock,
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080
            }
        ));
        assert!(!intersects(dock, RECT { bottom: 900, ..dock }));
        assert!(!intersects(
            dock,
            RECT {
                top: 950,
                bottom: 1080,
                ..dock
            }
        ));
    }
}

//! Watches a menu opened from a tray icon in the flyout, to close the flyout
//! once the user leaves the menu. The menu belongs to the icon's app, so the
//! dock follows it through window events and a mouse hook.

use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::core::Owned;

use super::*;

/// What a [`WM_FLYOUT_MENU`] reports while an icon's menu, opened from the
/// flyout, is shown. Its `lParam` is the window, or the pressed point.
const MENU_FOREGROUND: usize = 0;
/// A Win32 menu popup opened (`EVENT_SYSTEM_MENUPOPUPSTART`).
const MENU_POPUP: usize = 1;
/// A top-level window appeared; Qt and Steam menus are plain windows.
const MENU_SHOWN: usize = 2;
/// A menu popup ended, or a window hid or was destroyed.
const MENU_CLOSED: usize = 3;
/// A mouse button went down anywhere, from the low-level mouse hook.
const MENU_PRESS: usize = 4;

/// Poll for clicks if the flyout could not take focus. While an icon's menu
/// is open, its mouse hook checks clicks against the menu instead.
pub(super) fn poll_flyout_clicks(open: bool, held: bool, menu: bool) -> bool {
    open && !held && !menu
}

/// Passes window events on to the flyout while an icon's menu is shown.
pub(super) fn forward_flyout_menu_event(event: u32, hwnd: HWND, object: i32, child: i32) {
    let target = FLYOUT_MENU_TARGET.with(Cell::get);
    if target.is_invalid() {
        return;
    }
    let window = object == OBJID_WINDOW.0 && child == 0 && !hwnd.is_invalid();
    let kind = match event {
        EVENT_SYSTEM_FOREGROUND => MENU_FOREGROUND,
        EVENT_SYSTEM_MENUPOPUPSTART if !hwnd.is_invalid() => MENU_POPUP,
        EVENT_SYSTEM_MENUPOPUPEND if !hwnd.is_invalid() => MENU_CLOSED,
        EVENT_OBJECT_SHOW if window => MENU_SHOWN,
        EVENT_OBJECT_HIDE | EVENT_OBJECT_DESTROY if window => MENU_CLOSED,
        _ => return,
    };
    unsafe {
        let _ = PostMessageW(Some(target), WM_FLYOUT_MENU, WPARAM(kind), LPARAM(hwnd.0 as isize));
    }
}

/// Reports each mouse press while an icon's menu is shown. Posted, so the
/// hook returns at once and never delays input.
unsafe extern "system" fn flyout_mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32
            && matches!(
                wp.0 as u32,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
            )
        {
            let target = FLYOUT_MENU_TARGET.with(Cell::get);
            if !target.is_invalid() {
                let point = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
                let _ = PostMessageW(Some(target), WM_FLYOUT_MENU, WPARAM(MENU_PRESS), point_lparam(point));
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

/// A process told apart from later ones that reuse its ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcessIdentity {
    pid: u32,
    /// Creation time, in 100 ns units since 1601.
    created: u64,
}

/// The running process `pid`, or None when it can't be opened.
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    if pid == 0 {
        return None;
    }
    // SAFETY: the handle is this call's own; `Owned` closes it once.
    let handle = unsafe { Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?) };
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    unsafe { GetProcessTimes(*handle, created, exited, kernel, user) }.ok()?;
    Some(ProcessIdentity {
        pid,
        created: (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime),
    })
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Whether `hwnd` looks like a menu rather than an app's main window.
/// Menus differ by toolkit: Win32 and Qt draw captionless popups, while
/// Steam's has caption bits but is topmost and a tool window.
fn menu_like(hwnd: HWND) -> bool {
    let style = WINDOW_STYLE(unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32);
    let ex = WINDOW_EX_STYLE(unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32);
    ex.contains(WS_EX_TOPMOST)
        || ex.contains(WS_EX_TOOLWINDOW)
        || (style.contains(WS_POPUP) && !style.contains(WS_CAPTION))
}

/// An owned flyout can be raised along with its dock after the menu opens.
/// Restore its place below the menu only when their order has changed.
fn keep_flyout_below_menu(flyout: HWND, menu: HWND) {
    unsafe {
        let mut above = GetWindow(menu, GW_HWNDPREV).unwrap_or_default();
        while !above.is_invalid() {
            if above == flyout {
                let _ = SetWindowPos(flyout, Some(menu), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                return;
            }
            above = GetWindow(above, GW_HWNDPREV).unwrap_or_default();
        }
    }
}

/// Whether `process` descends from `ancestor`. None when that can't be
/// confirmed, such as when a process in between can't be opened.
fn descends_from(process: ProcessIdentity, ancestor: ProcessIdentity) -> Option<bool> {
    // SAFETY: the snapshot is this call's own; `Owned` closes it once.
    let snapshot = unsafe { Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?) };
    let mut parents = HashMap::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    unsafe {
        let mut more = Process32FirstW(*snapshot, &mut entry).is_ok();
        while more {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            more = Process32NextW(*snapshot, &mut entry).is_ok();
        }
    }
    descends(process, ancestor, |pid| parents.get(&pid).copied(), process_identity)
}

/// Walks `process`'s parents. A parent ID is only a hint: once the parent
/// exits, its ID can be reused, so each parent must be confirmed to have
/// started before its child.
fn descends(
    process: ProcessIdentity,
    ancestor: ProcessIdentity,
    parent_of: impl Fn(u32) -> Option<u32>,
    identity: impl Fn(u32) -> Option<ProcessIdentity>,
) -> Option<bool> {
    let mut child = process;
    // Reused IDs can make a chain loop; walk a bounded depth.
    for _ in 0..32 {
        let Some(parent) = parent_of(child.pid) else {
            return Some(false);
        };
        if parent == 0 || parent == child.pid {
            return Some(false);
        }
        if parent == ancestor.pid {
            return Some(ancestor.created <= child.created && identity(parent)? == ancestor);
        }
        let parent = identity(parent)?;
        if parent.created > child.created {
            // The real parent exited and another process took its ID.
            return Some(false);
        }
        child = parent;
    }
    Some(false)
}

impl State {
    /// Keeps the flyout open beside the menu that process `pid` is about to
    /// show, and starts watching for that menu to close. False if the process
    /// can't be identified or the hooks can't be set; the flyout then closes.
    pub(super) fn start_flyout_menu(&mut self, pid: u32) -> bool {
        let Some(owner) = process_identity(pid) else {
            return false;
        };
        if self.flyout_menu != Some(owner) {
            // Kin found for another app, or an earlier process with this PID.
            self.flyout_kin.clear();
        }
        self.flyout_menu = Some(owner);
        self.flyout_menus.clear();
        self.flyout_own_press = false;
        if self.flyout_hooks.is_some() {
            return true;
        }
        unsafe {
            // Foreground, show, hide and destroy events already reach
            // `window_event` through the dock's own hooks.
            let menus = SetWinEventHook(
                EVENT_SYSTEM_MENUPOPUPSTART,
                EVENT_SYSTEM_MENUPOPUPEND,
                None,
                Some(window_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            // Toolkit menus that never take the foreground, like Qt's, only
            // close on a click elsewhere, which no window event reports.
            let instance = GetModuleHandleW(None).ok().map(HINSTANCE::from);
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(flyout_mouse), instance, 0);
            match mouse {
                Ok(mouse) if !menus.is_invalid() => {
                    self.flyout_hooks = Some((menus, mouse));
                    FLYOUT_MENU_TARGET.with(|target| target.set(self.flyout));
                    true
                }
                result => {
                    match result {
                        Ok(mouse) => {
                            eprintln!("Flyout menu hooks: no menu event hook");
                            let _ = UnhookWindowsHookEx(mouse);
                        }
                        Err(error) => eprintln!("Flyout menu hooks: {error}"),
                    }
                    if !menus.is_invalid() {
                        let _ = UnhookWinEvent(menus);
                    }
                    self.flyout_menu = None;
                    false
                }
            }
        }
    }

    /// Stops watching an icon's menu. The flyout itself stays as it is.
    pub(super) fn end_flyout_menu(&mut self) {
        FLYOUT_MENU_TARGET.with(|target| target.set(HWND::default()));
        if let Some((menus, mouse)) = self.flyout_hooks.take() {
            unsafe {
                let _ = UnhookWinEvent(menus);
                let _ = UnhookWindowsHookEx(mouse);
            }
        }
        self.flyout_menu = None;
        self.flyout_kin.clear();
        self.flyout_menus.clear();
        self.flyout_own_press = false;
    }

    /// Handles a [`WM_FLYOUT_MENU`] report. True when the user left the menu
    /// and the flyout: the menu closed, another app took the foreground, or
    /// a press landed outside both.
    pub(super) fn flyout_menu_event(&mut self, kind: usize, lp: LPARAM) -> bool {
        if self.flyout_menu.is_none() {
            return false;
        }
        let ours = std::process::id();
        let window = HWND(lp.0 as _);
        match kind {
            MENU_FOREGROUND => {
                let foreground = unsafe { GetForegroundWindow() };
                let pid = window_pid(foreground);
                if foreground.is_invalid() || pid == ours {
                    return false;
                }
                // Unconfirmed identity counts as another app.
                if self.flyout_app(pid) != Some(true) {
                    return true;
                }
                if unsafe { IsWindowVisible(foreground) }.as_bool() && menu_like(foreground) {
                    self.track_flyout_menu(foreground);
                }
                false
            }
            MENU_POPUP | MENU_SHOWN => {
                // Shows of unrelated windows are no reason to close.
                let shown = kind == MENU_POPUP || unsafe { IsWindowVisible(window) }.as_bool();
                if shown && menu_like(window) && self.flyout_app(window_pid(window)) == Some(true) {
                    self.track_flyout_menu(window);
                }
                false
            }
            MENU_CLOSED => {
                if self.flyout_menus.is_empty() {
                    return false;
                }
                self.flyout_menus
                    .retain(|&menu| menu != window && unsafe { IsWindowVisible(menu) }.as_bool());
                if !self.flyout_menus.is_empty() {
                    return false;
                }
                if std::mem::take(&mut self.flyout_own_press) {
                    // A press on the flyout dismissed the menu; the flyout
                    // handles that press itself, as without a menu.
                    self.end_flyout_menu();
                    return false;
                }
                true
            }
            MENU_PRESS => {
                let point = lparam_point(lp);
                let target = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
                if target.is_invalid() {
                    return true;
                }
                // The dock and flyout handle their own clicks, chevron included.
                let pid = window_pid(target);
                self.flyout_own_press = pid == ours;
                if self.flyout_own_press {
                    return false;
                }
                !(menu_like(target) && self.flyout_app(pid) == Some(true))
            }
            _ => false,
        }
    }

    /// Remembers one of the app's menu windows and keeps the flyout below it.
    fn track_flyout_menu(&mut self, menu: HWND) {
        if !self.flyout_menus.contains(&menu) {
            self.flyout_menus.push(menu);
        }
        keep_flyout_below_menu(self.flyout, menu);
    }

    /// Whether process `pid` is the flyout menu's app or one of its
    /// descendants. None when its identity can't be confirmed.
    fn flyout_app(&mut self, pid: u32) -> Option<bool> {
        let owner = self.flyout_menu?;
        let process = process_identity(pid)?;
        if process == owner || self.flyout_kin.contains(&process) {
            return Some(true);
        }
        let kin = descends_from(process, owner)?;
        if kin {
            self.flyout_kin.push(process);
        }
        Some(kin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regular_poll_leaves_clicks_to_the_tray_menu_hook() {
        assert!(!poll_flyout_clicks(true, false, true));
        assert!(poll_flyout_clicks(true, false, false));
        assert!(!poll_flyout_clicks(true, true, false));
        assert!(!poll_flyout_clicks(false, false, false));
    }

    #[test]
    fn menu_kin_needs_each_parent_to_be_older_than_its_child() {
        let p = |pid, created| ProcessIdentity { pid, created };
        // steam (1) → steamwebhelper (2) → steamwebhelper (3)
        let tree = [(p(1, 10), 0), (p(2, 20), 1), (p(3, 30), 2)];
        let parent_of = |pid| tree.iter().find(|(p, _)| p.pid == pid).map(|&(_, parent)| parent);
        let identity = |pid| tree.iter().find(|(p, _)| p.pid == pid).map(|&(p, _)| p);
        assert_eq!(descends(p(2, 20), p(1, 10), parent_of, identity), Some(true));
        assert_eq!(descends(p(3, 30), p(1, 10), parent_of, identity), Some(true));
        assert_eq!(descends(p(1, 10), p(3, 30), parent_of, identity), Some(false));
        // The menu's app exited and a newer process took its ID.
        assert_eq!(descends(p(2, 20), p(1, 25), parent_of, identity), Some(false));
        // A process started before the app can't be its child, whatever its parent ID says.
        assert_eq!(descends(p(2, 5), p(1, 10), parent_of, identity), Some(false));
        // An intermediate parent that took a dead parent's ID breaks the chain.
        let reused = |pid| {
            identity(pid).map(|p| {
                if p.pid == 2 {
                    ProcessIdentity { created: 40, ..p }
                } else {
                    p
                }
            })
        };
        assert_eq!(descends(p(3, 30), p(1, 10), parent_of, reused), Some(false));
        // A parent in between that can't be opened can't be confirmed.
        let hidden = |pid| identity(pid).filter(|p| p.pid != 2);
        assert_eq!(descends(p(3, 30), p(1, 10), parent_of, hidden), None);
    }

    #[test]
    fn own_process_has_a_stable_identity() {
        let pid = std::process::id();
        let first = process_identity(pid).unwrap();
        assert_eq!(process_identity(pid), Some(first));
        assert_eq!(process_identity(0), None);
    }

    #[test]
    fn flyout_stays_below_menu_after_its_owner_is_raised() {
        unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        unsafe {
            let class_name = w!("Wisp.Test.FlyoutMenuOrder");
            let instance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                lpszClassName: class_name,
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let create = |owner| {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    class_name,
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    100,
                    100,
                    owner,
                    None,
                    Some(instance),
                    None,
                )
                .unwrap()
            };
            let dock = create(None);
            let flyout = create(Some(dock));
            let menu = create(None);
            let raise = |hwnd| {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
                .unwrap();
            };
            raise(menu);
            keep_flyout_below_menu(flyout, menu);
            let initial_order = FindWindowW(class_name, None).unwrap() == menu;
            raise(dock);
            let owner_raised_flyout = FindWindowW(class_name, None).unwrap() == flyout;
            keep_flyout_below_menu(flyout, menu);
            let repaired_order = FindWindowW(class_name, None).unwrap() == menu;
            let still_topmost = WINDOW_EX_STYLE(GetWindowLongW(flyout, GWL_EXSTYLE) as u32).contains(WS_EX_TOPMOST);
            DestroyWindow(menu).unwrap();
            DestroyWindow(flyout).unwrap();
            DestroyWindow(dock).unwrap();
            UnregisterClassW(class_name, Some(instance)).unwrap();
            assert!(initial_order, "An already-correct menu order must be preserved");
            assert!(owner_raised_flyout, "The test must reproduce a later owner raise");
            assert!(repaired_order, "The menu must return above the flyout");
            assert!(still_topmost, "The flyout must remain in the topmost band");
        }
    }
}

//! Keeps room for a dock that stays visible: a hidden app bar along the
//! dock's edge of the primary screen. Windows keeps maximized windows out of
//! an app bar's space, shares the screen edge with other app bars, follows
//! display changes, and gives the space back when the app bar is removed or
//! Wisp exits.

use std::cell::Cell;
use std::os::windows::io::AsRawHandle;
use std::sync::Mutex;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromRect,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABM_GETTASKBARPOS, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED,
    APPBARDATA, SHAllocShared, SHAppBarMessage, SHFreeShared, SHLockShared, SHUnlockShared,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, HRESULT, Result, w};

/// Which edge the app bar keeps, shared with the dock's `dock_edge`.
use crate::dock::logic::Edge;
/// Windows sends app bar notifications with this message.
use crate::messages::WM_APPBAR;
/// Asks the space's thread to check the space is still kept.
use crate::messages::WM_CHECK;
use crate::messages::WM_DOCK_SPACE_PLACED;
/// Updates the reserved extent as the dock's icon size changes.
use crate::messages::WM_SET_HEIGHT;
/// Windows sends no message when it works the work area out again without
/// the space, so the space's thread also checks on a timer.
const CHECK_TIMER: usize = 1;
const CHECK_MS: u32 = 1000;

thread_local! {
    /// The edge the space is kept on, for the window procedure.
    static EDGE: Cell<Edge> = const { Cell::new(Edge::Bottom) };
    /// The space's extent in DIPs: a height across the bottom, a width down a side.
    static EXTENT: Cell<f32> = const { Cell::new(0.0) };
    /// The strip last claimed, in physical pixels.
    static STRIP: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
    /// The screen bounds and strip extent in pixels when it was last
    /// claimed, to tell a real display change from a broadcast.
    static PLACED_FOR: Cell<(RECT, i32)> = const { Cell::new((RECT { left: 0, top: 0, right: 0, bottom: 0 }, 0)) };
    /// Explorer broadcasts this after it restarts, which drops every app bar.
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// Checks left before the app bar may be registered afresh again.
    static BACKOFF: Cell<u32> = const { Cell::new(0) };
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
    static PUBLISHED: Cell<bool> = const { Cell::new(false) };
    static NOTIFY_PLACED: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

/// Checks between fresh registrations while Windows will not keep the space.
const REREGISTER_EVERY: u32 = 10;

struct Reservation {
    edge: Edge,
    hwnd: usize,
    monitor: RECT,
    strip: RECT,
}

static RESERVED: Mutex<Vec<Reservation>> = Mutex::new(Vec::new());

/// The strip Explorer assigned to `edge` on `monitor`, if it is still active.
pub fn reserved_rect(edge: Edge, monitor: RECT) -> Option<RECT> {
    RESERVED
        .lock()
        .ok()?
        .iter()
        .rev()
        .find(|reserved| reserved.edge == edge && reserved.monitor == monitor)
        .map(|reserved| reserved.strip)
}

/// How long quitting waits for the space to be given back. Explorer answers
/// within its own 5 s limit, so this only ends a wait that went wrong.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// The space lives on its own thread: Explorer answers an app bar message
/// that changes the work area only after every window has seen the change,
/// which takes about half a second, too long for the UI thread to wait.
pub struct DockSpace {
    hwnd: HWND,
    edge: Edge,
    thread: Option<JoinHandle<()>>,
}

impl DockSpace {
    /// Keeps `extent` DIPs free along `edge` of the primary screen.
    pub fn new(edge: Edge, extent: f32, notify_placed: Option<HWND>) -> Result<Self> {
        let (ready, started) = mpsc::channel();
        let owner = notify_placed.map_or(0, |hwnd| hwnd.0 as usize);
        let thread = std::thread::Builder::new()
            .name("dock space".into())
            .spawn(move || run(edge, extent, owner, ready))
            .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        match started.recv() {
            Ok(Ok(hwnd)) => Ok(Self {
                hwnd: HWND(hwnd as _),
                edge,
                thread: Some(thread),
            }),
            Ok(Err(code)) => {
                let _ = thread.join();
                Err(Error::from_hresult(code))
            }
            Err(_) => {
                let _ = thread.join();
                Err(Error::new(E_FAIL, "The dock space thread exited"))
            }
        }
    }

    /// Which edge this space keeps free.
    pub fn edge(&self) -> Edge {
        self.edge
    }

    pub fn placed(&self, hwnd: WPARAM) -> bool {
        hwnd.0 == self.hwnd.0 as usize
            && RESERVED
                .lock()
                .ok()
                .is_some_and(|slots| slots.iter().any(|reserved| reserved.hwnd == hwnd.0))
    }

    /// Claims the space again if something gave it away, such as the taskbar
    /// hider reclaiming the dock's strip.
    pub fn check(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CHECK, WPARAM(0), LPARAM(0));
        }
    }

    pub fn set_extent(&self, extent: f32) {
        unsafe {
            let _ = PostMessageW(
                Some(self.hwnd),
                WM_SET_HEIGHT,
                WPARAM(extent.to_bits() as usize),
                LPARAM(0),
            );
        }
    }

    /// Gives the space back and waits until Windows has, as before exiting.
    ///
    /// Removing the app bar makes Explorer tell every window about the new
    /// work area and wait for each, the caller's too. So this answers sent
    /// messages while it waits: a plain join kept Explorer, and with it the
    /// space's thread, waiting until Explorer gave up on the caller.
    pub fn close(mut self) {
        self.stop();
        let Some(thread) = self.thread.take() else { return };
        let handle = [HANDLE(thread.as_raw_handle())];
        let deadline = Instant::now() + CLOSE_WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
            let wait = unsafe { MsgWaitForMultipleObjectsEx(Some(&handle), left, QS_SENDMESSAGE, MWMO_INPUTAVAILABLE) };
            // The thread ended, or did not in time: Windows drops the app bar
            // with its window when Wisp exits.
            if wait.0 != WAIT_OBJECT_0.0 + 1 {
                break;
            }
            // Looking at the queue answers the sent messages.
            unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            }
        }
    }

    fn stop(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for DockSpace {
    /// The thread gives the space back on its own.
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop();
        }
    }
}

fn run(edge: Edge, extent: f32, owner: usize, ready: mpsc::Sender<std::result::Result<usize, HRESULT>>) {
    EDGE.set(edge);
    EXTENT.set(extent);
    NOTIFY_PLACED.set(HWND(owner as _));
    let hwnd = match create() {
        Ok(hwnd) => hwnd,
        Err(e) => {
            let _ = ready.send(Err(e.code()));
            return;
        }
    };
    // Before registering: Explorer may still be busy removing an earlier
    // space, and the UI thread must not wait for that.
    if ready.send(Ok(hwnd.0 as usize)).is_err() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }
    // A failure is retried by the check timer.
    if !register(hwnd) {
        eprintln!("could not keep space for the dock: {}", Error::from_thread());
    }
    unsafe {
        SetTimer(Some(hwnd), CHECK_TIMER, CHECK_MS, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn create() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("WispDockSpace");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(space_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        // Fails harmlessly when an earlier space registered it.
        RegisterClassW(&wc);
        TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        // Never shown: an app bar's window needs no pixels to keep its space.
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

/// Cheap when nothing changed, so it can run on a timer.
fn check(hwnd: HWND) {
    if EDGE.get().vertical() && !REGISTERED.get() {
        let backoff = BACKOFF.get();
        if backoff == 0 {
            register(hwnd);
            BACKOFF.set(REREGISTER_EVERY);
        } else {
            BACKOFF.set(backoff - 1);
        }
        return;
    }
    if kept() {
        return;
    }
    // Asking for the same strip again is usually enough; a fresh app bar if
    // Windows forgot this one.
    place(hwnd);
    let backoff = BACKOFF.get();
    if !kept() && backoff == 0 {
        unregister(hwnd);
        register(hwnd);
        BACKOFF.set(REREGISTER_EVERY);
    } else {
        BACKOFF.set(backoff.saturating_sub(1));
    }
}

/// Whether the work area stops before the strip on the dock's edge. Another
/// app bar further out on the same edge is fine.
fn kept() -> bool {
    // A new strip that needs to notify the launcher still needs a successful
    // placement, even if the work area already stops at the requested strip.
    if !NOTIFY_PLACED.get().is_invalid() {
        return false;
    }
    let Some((_, work, _)) = screen() else {
        return true;
    };
    let edge = EDGE.get();
    if edge.vertical() && PLACED_FOR.get().1 == 0 {
        return false;
    }
    let strip = STRIP.get();
    match edge {
        Edge::Bottom => work.bottom <= strip.top,
        Edge::Left => work.left >= strip.right,
        Edge::Right => work.right <= strip.left,
    }
}

fn bar(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uEdge: match EDGE.get() {
            Edge::Bottom => ABE_BOTTOM,
            Edge::Left => ABE_LEFT,
            Edge::Right => ABE_RIGHT,
        },
        ..Default::default()
    }
}

fn register(hwnd: HWND) -> bool {
    let mut data = bar(hwnd);
    data.uCallbackMessage = WM_APPBAR;
    if send(ABM_NEW, &mut data) == 0 {
        return false;
    }
    if EDGE.get().vertical() {
        REGISTERED.set(true);
    }
    place(hwnd);
    true
}

fn unregister(hwnd: HWND) {
    if EDGE.get().vertical() {
        REGISTERED.set(false);
    }
    let mut data = bar(hwnd);
    send(ABM_REMOVE, &mut data);
    if PUBLISHED.replace(false) {
        RESERVED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|reserved| reserved.hwnd != hwnd.0 as usize);
    }
}

/// `APPBARDATA` as `SHAppBarMessage` sends it to the taskbar: handles and
/// `lParam` in fixed sizes, so 32- and 64-bit callers share one format.
#[repr(C)]
#[derive(Clone, Copy)]
struct WireData {
    cb_size: u32,
    hwnd: u32,
    callback: u32,
    edge: u32,
    rc: RECT,
    lparam: i64,
}

#[repr(C)]
struct WireMessage {
    data: WireData,
    message: u32,
    /// Holds a `WireData` for messages that return a rectangle.
    shared: u64,
    shared_process: u32,
}

/// `SHAppBarMessage`, sent straight to Explorer's taskbar with the shared
/// block in Explorer's process. `SHAppBarMessage` finds the dock's tray
/// proxy instead and puts the block in Wisp's process; Explorer then answers
/// `ABM_SETPOS` without working the work area out again, so maximized
/// windows would cover the dock until something else made it.
fn send(message: u32, data: &mut APPBARDATA) -> usize {
    send_within(message, data, 5000).unwrap_or_else(|| unsafe { SHAppBarMessage(message, data) })
}

/// [`send`] with a time limit in milliseconds. `None` while Explorer has no
/// taskbar, zero if it did not answer in time.
pub(crate) fn send_within(message: u32, data: &mut APPBARDATA, limit: u32) -> Option<usize> {
    let (tray, explorer) = crate::tray_host::explorer_tray()?;
    let wire = WireData {
        cb_size: size_of::<WireData>() as u32,
        hwnd: data.hWnd.0 as usize as u32,
        callback: data.uCallbackMessage,
        edge: data.uEdge,
        rc: data.rc,
        lparam: data.lParam.0 as i64,
    };
    let returns_rect = matches!(message, ABM_QUERYPOS | ABM_SETPOS | ABM_GETTASKBARPOS);
    let shared = if returns_rect {
        unsafe { SHAllocShared(Some(&wire as *const _ as _), size_of::<WireData>() as u32, explorer) }
    } else {
        HANDLE::default()
    };
    let packet = WireMessage {
        data: wire,
        message,
        shared: shared.0 as usize as u64,
        shared_process: explorer,
    };
    let copy = COPYDATASTRUCT {
        dwData: 0,
        cbData: size_of::<WireMessage>() as u32,
        lpData: &packet as *const _ as *mut _,
    };
    let mut result = 0usize;
    unsafe {
        let _ = SendMessageTimeoutW(
            tray,
            WM_COPYDATA,
            WPARAM(data.hWnd.0 as usize),
            LPARAM(&copy as *const _ as isize),
            SMTO_ABORTIFHUNG,
            limit,
            Some(&mut result),
        );
        if !shared.is_invalid() && !shared.0.is_null() {
            let view = SHLockShared(shared, explorer) as *const WireData;
            if !view.is_null() {
                data.rc = (*view).rc;
                let _ = SHUnlockShared(view as _);
            }
            let _ = SHFreeShared(shared, explorer);
        }
    }
    Some(result)
}

/// The dock's screen's bounds and work area, and its extent for the space in
/// physical pixels. The main screen unless the user chose another.
fn screen() -> Option<(RECT, RECT, i32)> {
    unsafe {
        let monitor: HMONITOR = match crate::dock::fixed_screen() {
            Some(bounds) => MonitorFromRect(&bounds, MONITOR_DEFAULTTOPRIMARY),
            None => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut x, mut y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        let extent = (EXTENT.get() * y.max(96) as f32 / 96.0).round() as i32;
        Some((info.rcMonitor, info.rcWork, extent))
    }
}

/// Claims a strip on the dock's edge of its screen, inside any app bar
/// already there, at the screen's current scale.
fn place(hwnd: HWND) {
    let edge = EDGE.get();
    if edge.vertical() && !REGISTERED.get() {
        return;
    }
    let Some((monitor, _, extent)) = screen() else { return };
    let mut data = bar(hwnd);
    data.rc = monitor;
    // Windows moves the strip inward past other app bars on the same edge.
    let set_thickness = |rc: &mut RECT| match edge {
        Edge::Bottom => rc.top = rc.bottom - extent,
        Edge::Left => rc.right = rc.left + extent,
        Edge::Right => rc.left = rc.right - extent,
    };
    set_thickness(&mut data.rc);
    send(ABM_QUERYPOS, &mut data);
    set_thickness(&mut data.rc);
    let placed = send(ABM_SETPOS, &mut data) != 0;
    // The window never moves or shows, so it needs no ABM_WINDOWPOSCHANGED.
    // The bottom worker checks the last requested strip even when Explorer
    // returns zero. A handoff still requires successful placement.
    if placed || edge == Edge::Bottom {
        STRIP.set(data.rc);
        PLACED_FOR.set((monitor, extent));
    }
    if !placed {
        return;
    }
    let owner = NOTIFY_PLACED.get();
    if edge.vertical() || !owner.is_invalid() {
        let hwnd = hwnd.0 as usize;
        let mut slots = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|reserved| reserved.hwnd != hwnd);
        slots.push(Reservation {
            edge,
            hwnd,
            monitor,
            strip: data.rc,
        });
        PUBLISHED.set(true);
    }
    if !owner.is_invalid() {
        unsafe {
            if PostMessageW(Some(owner), WM_DOCK_SPACE_PLACED, WPARAM(hwnd.0 as usize), LPARAM(0)).is_ok() {
                NOTIFY_PLACED.set(HWND::default());
            }
        }
    }
}

/// Places the strip again only if the screen or strip extent changed, so a
/// broadcast caused by the strip itself does not repeat forever.
fn place_if_changed(hwnd: HWND) {
    let Some((monitor, _, extent)) = screen() else { return };
    if PLACED_FOR.get() != (monitor, extent) {
        place(hwnd);
    }
}

unsafe extern "system" fn space_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Another app bar or the taskbar changed: ask for the strip again.
        WM_APPBAR if wparam.0 as u32 == ABN_POSCHANGED => {
            place(hwnd);
            LRESULT(0)
        }
        WM_CHECK => {
            // The dock may have moved to another screen.
            place_if_changed(hwnd);
            check(hwnd);
            LRESULT(0)
        }
        WM_SET_HEIGHT => {
            EXTENT.set(f32::from_bits(wparam.0 as u32));
            place_if_changed(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == CHECK_TIMER => {
            // The dock may have moved to another screen while its
            // settings waited for a menu to close.
            place_if_changed(hwnd);
            check(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            unregister(hwnd);
            unsafe {
                let _ = DestroyWindow(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            // Explorer broadcasts these and waits; placing asks Explorer.
            unsafe {
                let _ = ReplyMessage(LRESULT(0));
            }
            place_if_changed(hwnd);
            LRESULT(0)
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.get() => {
            if EDGE.get().vertical() {
                REGISTERED.set(false);
                BACKOFF.set(0);
            }
            register(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

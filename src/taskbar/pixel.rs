//! Keeps one pixel free along the dock's edge of a second screen.
//!
//! A hidden app bar holds the pixel. Explorer counts app bars each time it
//! works the work area out, and moves maximized windows out of their space. A
//! work area set directly does neither: Explorer undoes it, and windows that
//! are already maximized still cover the whole screen.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

use super::state::{self, Rect, Retry};
use crate::dock::logic::Edge;
use crate::dock::space::send_within;
use crate::messages::WM_APPBAR;

/// Explorer reports a change before it has finished making it.
const SETTLE: Duration = Duration::from_millis(500);
/// Explorer can also work the work area out again without a message.
pub const LOOK: Duration = Duration::from_secs(30);

/// How long Explorer may take for a whole claim, and for a removal. Quitting
/// can have to wait for both, and gives everything five seconds.
const CLAIM: Duration = Duration::from_millis(2000);
const REMOVE: Duration = Duration::from_millis(1000);

thread_local! {
    /// The pending check: a timer of this thread's own message loop and when
    /// it is due.
    static TIMER: Cell<Option<(usize, Instant)>> = const { Cell::new(None) };
}

/// Checks the pixels after `wait`, or sooner if a check is due sooner.
pub fn check_in(wait: Duration) {
    let due = Instant::now() + wait;
    let pending = TIMER.get();
    if pending.is_some_and(|(_, sooner)| sooner <= due) {
        return;
    }
    let ms = wait.as_millis().clamp(1, i32::MAX as u128) as u32;
    let id = unsafe { SetTimer(None, pending.map_or(0, |(id, _)| id), ms, None) };
    // On failure the pending timer, if any, still runs.
    if id != 0 {
        TIMER.set(Some((id, due)));
    }
}

/// Whether a message from the thread's loop is the pending check.
pub fn is_check(msg: &MSG) -> bool {
    let Some((id, due)) = TIMER.get() else { return false };
    // A replaced timer can leave an early message in the queue.
    let early = Instant::now() + Duration::from_millis(50) < due;
    if !msg.hwnd.is_invalid() || msg.message != WM_TIMER || msg.wParam.0 != id || early {
        return false;
    }
    TIMER.set(None);
    unsafe {
        let _ = KillTimer(None, id);
    }
    true
}

pub struct Pixel {
    pub monitor: Rect,
    pub edge: Edge,
    hwnd: HWND,
    retry: Retry,
}

impl Pixel {
    /// Claims the pixel. Belongs to the calling thread, which must pump messages.
    pub fn new(monitor: Rect, edge: Edge) -> Result<Self> {
        let pixel = Self {
            monitor,
            edge,
            hwnd: create()?,
            retry: Retry::new(Instant::now()),
        };
        pixel.claim(Instant::now() + CLAIM);
        Ok(pixel)
    }

    /// The pixel is gone: claims it again unless that is too soon. Returns
    /// when to look next.
    pub fn lost(&mut self, now: Instant) -> Duration {
        self.retry.lost(now).unwrap_or_else(|| {
            // Afresh, in case Explorer forgot this app bar.
            let deadline = Instant::now() + CLAIM;
            ask(ABM_REMOVE, &mut self.bar(), deadline);
            self.claim(deadline);
            SETTLE
        })
    }

    fn claim(&self, deadline: Instant) {
        let mut data = self.bar();
        data.uCallbackMessage = WM_APPBAR;
        if !ask(ABM_NEW, &mut data, deadline) {
            return;
        }
        data.rc = state::edge_pixel(self.monitor, self.edge).into();
        // Explorer moves the strip inward past other app bars on this edge,
        // and leaves its thickness to us.
        if !ask(ABM_QUERYPOS, &mut data, deadline) {
            return;
        }
        match self.edge {
            Edge::Bottom => data.rc.top = data.rc.bottom - 1,
            Edge::Left => data.rc.right = data.rc.left + 1,
            Edge::Right => data.rc.left = data.rc.right - 1,
        }
        ask(ABM_SETPOS, &mut data, deadline);
    }

    fn bar(&self) -> APPBARDATA {
        APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: self.hwnd,
            uEdge: match self.edge {
                Edge::Bottom => ABE_BOTTOM,
                Edge::Left => ABE_LEFT,
                Edge::Right => ABE_RIGHT,
            },
            ..Default::default()
        }
    }
}

impl Drop for Pixel {
    fn drop(&mut self) {
        ask(ABM_REMOVE, &mut self.bar(), Instant::now() + REMOVE);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Sends an app bar message, unless `deadline` has passed. Whether Explorer
/// answered it in time with anything but zero.
fn ask(message: u32, data: &mut APPBARDATA, deadline: Instant) -> bool {
    let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
    left > 0 && send_within(message, data, left).is_some_and(|answer| answer != 0)
}

fn create() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("WispEdgePixel");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(pixel_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        // Fails harmlessly when an earlier pixel registered it.
        RegisterClassW(&wc);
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

unsafe extern "system" fn pixel_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Another app bar changed. Only look whether the pixel is still kept:
    // claiming it here would tell the other app bar, which could answer in
    // turn, without end.
    if msg == WM_APPBAR && wparam.0 as u32 == ABN_POSCHANGED {
        check_in(SETTLE);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pump(time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Changes the real desktop for a few seconds: maximized windows move by
    /// one pixel and back. Uses the left edge, away from the taskbar.
    #[test]
    #[ignore = "changes the desktop's work area for a few seconds"]
    fn explorer_keeps_the_pixel_and_takes_it_back() {
        let edge = Edge::Left;
        let work = |bounds: Rect| {
            let all = super::super::monitors().unwrap();
            all.iter().find(|monitor| monitor.bounds == bounds).unwrap().work
        };
        let monitor = super::super::monitors()
            .unwrap()
            .into_iter()
            .find(|monitor| !state::edge_is_free(monitor.bounds, monitor.work, edge))
            .expect("a screen with a free left edge");
        let (bounds, before) = (monitor.bounds, monitor.work);
        let pixel = Pixel::new(bounds, edge).unwrap();
        pump(Duration::from_secs(1));
        assert_eq!(work(bounds).left, bounds.left + 1);
        // Another app bar coming and going makes Explorer work it out again.
        let other = Pixel::new(bounds, Edge::Right).unwrap();
        pump(Duration::from_secs(1));
        drop(other);
        pump(Duration::from_secs(1));
        assert_eq!(work(bounds).left, bounds.left + 1);
        drop(pixel);
        pump(Duration::from_secs(1));
        assert_eq!(work(bounds), before);
    }
}

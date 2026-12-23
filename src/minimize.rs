//! Points Windows' native minimize/restore animation at the dock.
//!
//! A hidden window on its own thread answers HSHELL_GETMINRECT for windows on
//! the dock's monitor. It uses the requesting window's icon rectangle from
//! the most recent dock layout, or a centered band when the icon is absent
//! or scrolled out of view.

use std::sync::RwLock;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONULL, MonitorFromWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThreadId, GetCurrentThreadStackLimits};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result, w};

use crate::dock::logic::{self, Edge, RowLayout};

const HSHELL_GETMINRECT: usize = 5;

/// Resting screen rectangles in physical pixels, with icons sorted by HWND.
#[derive(PartialEq)]
struct Target {
    band: RECT,
    monitor: usize,
    icons: Vec<(isize, RECT)>,
}

impl Target {
    fn rect_for(&self, hwnd: isize) -> RECT {
        self.icons
            .binary_search_by_key(&hwnd, |&(window, _)| window)
            .map_or(self.band, |index| self.icons[index].1)
    }
}

static TARGET: RwLock<Option<Target>> = RwLock::new(None);

thread_local! {
    /// The message id is process-wide but chosen at runtime.
    static SHELL_MESSAGE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub fn set(monitor: HMONITOR, band: RECT, mut icons: Vec<(isize, RECT)>) {
    icons.sort_unstable_by_key(|&(hwnd, _)| hwnd);
    let next = Some(Target {
        band,
        monitor: monitor.0 as usize,
        icons,
    });
    let mut target = TARGET.write().unwrap_or_else(|e| e.into_inner());
    if *target != next {
        *target = next;
    }
}

pub fn clear() {
    *TARGET.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// A centered band spanning the dock's thickness on any edge.
pub fn target_rect(edge: Edge, dock: RECT, band: i32) -> Option<RECT> {
    let width = dock.right - dock.left;
    let height = dock.bottom - dock.top;
    if width <= 0 || height <= 0 {
        return None;
    }
    let mut rect = dock;
    if edge.vertical() {
        let band = band.clamp(1, height);
        rect.top += height / 2 - band / 2;
        rect.bottom = rect.top + band;
    } else {
        let band = band.clamp(1, width);
        rect.left += (width - band) / 2;
        rect.right = rect.left + band;
    }
    Some(rect)
}

/// Matches the renderer's pixel snapping and side-band translation at rest.
pub fn icon_rect(row: RowLayout, dock: RECT, dpi: u32, slot: usize, size: f32) -> RECT {
    let scale = logic::layout_scale(size);
    let px = |dip: f32| logic::icon_pixels(dpi, dip);
    let along = row.left(slot, scale);
    let [left, top, right, bottom] = row.app_icon_bounds(slot, along, scale, size, 0.0);
    let (x, y) = if row.edge.vertical() {
        let cross = row.cross_left(row.button_cross(slot, scale), scale);
        (dock.left + px(cross - along), dock.top + px(along))
    } else {
        (dock.left, dock.top)
    };
    RECT {
        left: x + px(left),
        top: y + px(top),
        right: x + px(right),
        bottom: y + px(bottom),
    }
}

fn within(range_lo: usize, range_hi: usize, ptr: usize, len: usize) -> bool {
    ptr >= range_lo && ptr.checked_add(len).is_some_and(|end| end <= range_hi)
}

fn sent_stack_buffer(lparam: LPARAM) -> bool {
    if lparam.0 == 0 || unsafe { InSendMessageEx(None) } & ISMEX_SEND == 0 {
        return false;
    }
    let (mut low, mut high) = (0, 0);
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    within(low, high, lparam.0 as usize, size_of::<SHELLHOOKINFO>())
}

/// The shell passes 16-bit rectangle coordinates in this message, despite the
/// public `SHELLHOOKINFO` declaring a `RECT` of longs.
#[repr(C)]
struct ShellHookRect {
    hwnd: HWND,
    rect: [i16; 4],
}

fn short(value: i32) -> i16 {
    value.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == SHELL_MESSAGE.get() && wparam.0 == HSHELL_GETMINRECT && sent_stack_buffer(lparam) {
        let info = lparam.0 as *mut ShellHookRect;
        // Hold the target through the write so clearing it also ends use of the old rectangle.
        let target = TARGET.read().unwrap_or_else(|e| e.into_inner());
        let requesting = unsafe { std::ptr::addr_of!((*info).hwnd).read_unaligned() };
        if let Some(target) = target.as_ref()
            && target.monitor != 0
            && unsafe { IsWindow(Some(requesting)).as_bool() }
            && unsafe { MonitorFromWindow(requesting, MONITOR_DEFAULTTONULL).0 as usize == target.monitor }
        {
            let RECT {
                left,
                top,
                right,
                bottom,
            } = target.rect_for(requesting.0 as isize);
            unsafe {
                std::ptr::addr_of_mut!((*info).rect).write_unaligned([
                    short(left),
                    short(top),
                    short(right),
                    short(bottom),
                ]);
            }
            return LRESULT(1);
        }
    }
    if msg == WM_CLOSE {
        unsafe {
            let _ = DeregisterShellHookWindow(hwnd);
            let _ = DestroyWindow(hwnd);
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Owns the message-loop thread that answers the shell hook.
pub struct Hook {
    hwnd: HWND,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Hook {
    pub fn start() -> Result<Self> {
        let (ready, started) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("minimize animation".into())
            .spawn(move || run(ready))
            .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        match started.recv() {
            Ok(Ok((hwnd, thread_id))) => Ok(Self {
                hwnd: HWND(hwnd as _),
                thread_id,
                thread: Some(thread),
            }),
            Ok(Err(code)) => {
                let _ = thread.join();
                Err(Error::from_hresult(code))
            }
            Err(_) => {
                let _ = thread.join();
                Err(Error::new(E_FAIL, "Minimize hook thread exited"))
            }
        }
    }

    pub fn close(mut self) {
        self.stop();
        self.finish_thread();
    }

    fn stop(&self) {
        unsafe {
            if PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).is_err() {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn finish_thread(&mut self) {
        let Some(thread) = self.thread.take() else { return };
        let deadline = Instant::now() + Duration::from_millis(500);
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop();
            self.finish_thread();
        }
    }
}

fn run(ready: mpsc::Sender<std::result::Result<(usize, u32), windows::core::HRESULT>>) {
    SHELL_MESSAGE.set(unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) });
    if SHELL_MESSAGE.get() == 0 {
        let _ = ready.send(Err(Error::from_thread().code()));
        return;
    }
    let hwnd = match create() {
        Ok(hwnd) => hwnd,
        Err(e) => {
            let _ = ready.send(Err(e.code()));
            return;
        }
    };
    if !unsafe { RegisterShellHookWindow(hwnd) }.as_bool() {
        let error = Error::from_thread();
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        let _ = ready.send(Err(error.code()));
        return;
    }
    let thread_id = unsafe { GetCurrentThreadId() };
    if ready.send(Ok((hwnd.0 as usize, thread_id))).is_err() {
        unsafe {
            let _ = DeregisterShellHookWindow(hwnd);
            let _ = DestroyWindow(hwnd);
        }
        return;
    }
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DeregisterShellHookWindow(hwnd);
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn create() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("Wisp.MinimizeHook");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        // Fails harmlessly when an earlier hook registered it.
        let _ = RegisterClassW(&wc);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_range_includes_both_boundaries_and_rejects_overflow() {
        assert!(within(100, 200, 100, 100));
        assert!(within(100, 200, 120, 10));
        assert!(within(100, 200, 199, 1));
        assert!(!within(100, 200, 99, 1));
        assert!(!within(100, 200, 199, 2));
        assert!(!within(100, 200, 200, 1));
        assert!(!within(200, 100, 150, 1));
        assert!(!within(0, usize::MAX, usize::MAX - 1, 2));
    }

    fn dock(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn bottom_target_is_a_band_of_the_dock_row() {
        assert_eq!(
            target_rect(Edge::Bottom, dock(-1920, 900, 0, 960), 48),
            Some(dock(-984, 900, -936, 960))
        );
    }

    #[test]
    fn side_target_is_a_band_of_the_dock_column() {
        let left = target_rect(Edge::Left, dock(0, 100, 56, 980), 48).unwrap();
        assert_eq!(left, dock(0, 516, 56, 564));
        let right = target_rect(Edge::Right, dock(1864, 100, 1920, 980), 48).unwrap();
        assert_eq!(right, dock(1864, 516, 1920, 564));
    }

    #[test]
    fn a_band_larger_than_the_dock_stays_inside_it() {
        let rect = target_rect(Edge::Left, dock(0, 100, 56, 180), 480).unwrap();
        assert_eq!(rect, dock(0, 100, 56, 180));
        let rect = target_rect(Edge::Bottom, dock(-10, 900, 10, 960), 48).unwrap();
        assert_eq!(rect, dock(-10, 900, 10, 960));
        assert_eq!(target_rect(Edge::Bottom, dock(0, 900, 0, 960), 48), None);
    }

    fn row(edge: Edge) -> RowLayout<'static> {
        RowLayout {
            launcher: true,
            button_width: None,
            icon_only: 0,
            apps: logic::AppLayout {
                count: 2,
                pinned: 1,
                edge,
            },
            order: &logic::DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            status: logic::StatusPlacement {
                group: [false; 4],
                icons: [false; 4],
            },
            percent_width: 0.0,
            edge,
            shown: None,
        }
    }

    #[test]
    fn icon_rect_matches_bottom_layout_at_fractional_dpi() {
        let row = row(Edge::Bottom);
        let bar = dock(-400, 900, 0, 970);
        assert_eq!(icon_rect(row, bar, 120, 1, 32.0), dock(-325, 913, -285, 953));
        assert_eq!(icon_rect(row, bar, 120, 2, 32.0), dock(-264, 913, -224, 953));
    }

    #[test]
    fn icon_rect_matches_side_layout_at_fractional_dpi() {
        let left = dock(-1920, -200, -1860, 280);
        let right = dock(-60, -200, 0, 280);
        assert_eq!(
            icon_rect(row(Edge::Left), left, 120, 1, 32.0),
            dock(-1910, -104, -1870, -64)
        );
        assert_eq!(
            icon_rect(row(Edge::Right), right, 120, 2, 32.0),
            dock(-50, -28, -10, 12)
        );
    }

    #[test]
    fn windows_in_the_same_slot_share_a_rect_and_missing_windows_use_the_band() {
        let first = dock(60, 910, 92, 942);
        let second = dock(109, 910, 141, 942);
        let band = dock(98, 900, 142, 956);
        let target = Target {
            band,
            monitor: 1,
            icons: vec![(10, first), (20, second), (30, first)],
        };
        assert_eq!(target.rect_for(10), first);
        assert_eq!(target.rect_for(20), second);
        assert_eq!(target.rect_for(30), first);
        assert_eq!(target.rect_for(15), band);
    }

    #[test]
    fn short_clamps_virtual_desktop_coordinates() {
        assert_eq!(short(i32::MAX), i16::MAX);
        assert_eq!(short(i32::MIN), i16::MIN);
        assert_eq!(short(1920), 1920);
    }
}

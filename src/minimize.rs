//! Points Windows' native minimize/restore animation at the dock.
//!
//! The system asks shell hook listeners where a window should shrink to. With
//! the taskbar hidden, that answer still comes from the bottom taskbar, so a
//! side dock's windows animate from the wrong edge. A hidden window on its own
//! thread answers that one shell message with a band of the dock instead.
//! Bottom is left alone: it already has the animation the user expects.

use std::sync::RwLock;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect, MonitorFromWindow};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result, w};

use crate::dock::logic::Edge;

const HSHELL_GETMINRECT: usize = 5;

/// The dock band a window shrinks into, in physical pixels. `None` leaves the
/// system's own answer alone, which is right for the bottom taskbar.
#[derive(Clone, Copy)]
struct Target {
    edge: Edge,
    rect: RECT,
    monitor: usize,
}

static TARGET: RwLock<Option<Target>> = RwLock::new(None);

thread_local! {
    /// The message id is process-wide but chosen at runtime.
    static SHELL_MESSAGE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Sets the animation target, or clears it when the dock is absent or bottom.
pub fn set(edge: Edge, rect: Option<RECT>) {
    let target = rect.map(|rect| Target {
        edge,
        rect,
        monitor: unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).0 as usize },
    });
    if let Ok(mut slot) = TARGET.write() {
        *slot = target;
    }
}

/// The band of `dock` a window shrinks into. Down a side it is one icon's
/// thickness, centered on the column; across the bottom there is nothing to
/// override.
pub fn target_rect(edge: Edge, dock: RECT, band: i32) -> Option<RECT> {
    let thickness = dock.right - dock.left;
    let height = dock.bottom - dock.top;
    if thickness <= 0 || height <= 0 {
        return None;
    }
    let half = (band.min(height).max(1) / 2).min(height / 2);
    let middle = dock.top + height / 2;
    match edge {
        Edge::Bottom => None,
        Edge::Left | Edge::Right => Some(RECT {
            left: dock.left,
            top: middle - half,
            right: dock.left + thickness,
            bottom: middle + half + (band.min(height).max(1) % 2),
        }),
    }
}

fn answer(hwnd: HWND) -> Option<RECT> {
    TARGET
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .filter(|target| {
            target.edge.vertical()
                && target.monitor != 0
                && unsafe { IsWindow(Some(hwnd)).as_bool() }
                && unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).0 as usize == target.monitor }
        })
        .map(|target| target.rect)
}

/// The shell passes 16-bit rectangle coordinates in this message, despite the
/// public `SHELLHOOKINFO` declaring a `RECT` of longs.
#[repr(C)]
struct ShellHookRect {
    hwnd: HWND,
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

fn short(value: i32) -> i16 {
    value.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == SHELL_MESSAGE.get() && wparam.0 == HSHELL_GETMINRECT && lparam.0 != 0 {
        let process = unsafe { GetCurrentProcess() };
        let mut info = ShellHookRect {
            hwnd: HWND::default(),
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut read = 0;
        if unsafe {
            ReadProcessMemory(
                process,
                lparam.0 as *const std::ffi::c_void,
                (&mut info as *mut ShellHookRect).cast(),
                std::mem::size_of::<ShellHookRect>(),
                Some(&mut read),
            )
        }
        .is_ok()
            && read == std::mem::size_of::<ShellHookRect>()
            && let Some(rect) = answer(info.hwnd)
        {
            info.left = short(rect.left);
            info.top = short(rect.top);
            info.right = short(rect.right);
            info.bottom = short(rect.bottom);
            let mut written = 0;
            if unsafe {
                WriteProcessMemory(
                    process,
                    lparam.0 as *mut std::ffi::c_void,
                    (&info as *const ShellHookRect).cast(),
                    std::mem::size_of::<ShellHookRect>(),
                    Some(&mut written),
                )
            }
            .is_ok()
                && written == std::mem::size_of::<ShellHookRect>()
            {
                return LRESULT(1);
            }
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

    fn dock(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn bottom_keeps_the_native_animation() {
        assert_eq!(target_rect(Edge::Bottom, dock(0, 900, 1920, 960), 48), None);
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
    }

    #[test]
    fn short_clamps_virtual_desktop_coordinates() {
        assert_eq!(short(i32::MAX), i16::MAX);
        assert_eq!(short(i32::MIN), i16::MIN);
        assert_eq!(short(1920), 1920);
    }
}

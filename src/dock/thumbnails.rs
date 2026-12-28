//! Popup-owned DWM thumbnails and the Chromium rendering signal.

use super::logic;
use std::sync::Once;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, IsIconic, LWA_ALPHA, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, ShowWindow, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

/// Physical height below which a minimized source is only its caption stub.
const MIN_ICONIC_FRAME: usize = 96;
const SIGNAL_CLASS: PCWSTR = w!("TaskListThumbnailWnd");

/// A registered source and its latest pixel dimensions.
struct Preview {
    id: isize,
    size: (usize, usize),
}

/// Popup-owned DWM registrations.
#[derive(Default)]
pub struct Thumbnails {
    previews: Vec<Option<Preview>>,
    signal: HWND,
    targets: Vec<isize>,
    dpi: u32,
    /// Aspect-derived tile widths, in DIPs.
    pub widths: Vec<f32>,
    /// Number of sources with room in the popup.
    pub visible: usize,
    /// Where the visible tiles sit, set with the popup's size.
    pub grid: logic::ThumbGrid,
}

impl Thumbnails {
    /// Creates an empty preview list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether there are any sources to animate.
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// Releases registrations and the signal window.
    pub fn close(&mut self) {
        for preview in self.previews.drain(..).flatten() {
            unsafe {
                let _ = DwmUnregisterThumbnail(preview.id);
            }
        }
        if !self.signal.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.signal, SW_HIDE);
                let _ = DestroyWindow(self.signal);
            }
            self.signal = HWND::default();
        }
        self.targets.clear();
        self.widths.clear();
        self.visible = 0;
    }

    /// Minimized or unavailable sources use the application icon.
    pub fn fallback(&self, column: usize) -> bool {
        self.previews
            .get(column)
            .is_none_or(|p| p.as_ref().is_none_or(|p| p.size.0 == 0 || p.size.1 == 0))
    }

    /// The signal must be visible before registration so Chromium resumes painting.
    pub fn sync(&mut self, popup: HWND, targets: &[isize], dpi: u32) {
        if self.targets == targets && self.dpi == dpi {
            self.refresh_sizes();
            return;
        }
        self.close();
        self.targets = targets.to_vec();
        self.dpi = dpi;
        if targets.is_empty() {
            return;
        }
        if let Ok(instance) = unsafe { GetModuleHandleW(None) } {
            // Register lazily, once per process; text lists allocate no resources.
            static REGISTER: Once = Once::new();
            REGISTER.call_once(|| {
                let class = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(signal_wndproc),
                    hInstance: instance.into(),
                    lpszClassName: SIGNAL_CLASS,
                    ..Default::default()
                };
                unsafe { RegisterClassExW(&class) };
            });
            self.signal = unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                    SIGNAL_CLASS,
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    Some(popup),
                    None,
                    Some(instance.into()),
                    None,
                )
            }
            .unwrap_or_default();
            if !self.signal.is_invalid() {
                unsafe {
                    let _ = SetLayeredWindowAttributes(self.signal, COLORREF(0), 0, LWA_ALPHA);
                    let _ = ShowWindow(self.signal, SW_SHOWNOACTIVATE);
                }
            }
        }
        for &target in targets {
            let preview = unsafe { DwmRegisterThumbnail(popup, HWND(target as _)) }
                .ok()
                .map(|id| Preview { id, size: (0, 0) });
            let (w, h) = preview.as_ref().map(|p| p.size).unwrap_or_default();
            self.widths.push(logic::thumbnail_tile_width(w, h));
            self.previews.push(preview);
        }
        self.refresh_sizes();
    }

    /// Refreshes source sizes without replacing any DWM registration.
    /// Returns whether any source geometry changed, including within a width clamp.
    pub fn refresh_sizes(&mut self) -> bool {
        let mut changed = false;
        for (column, preview) in self.previews.iter_mut().enumerate() {
            if let Some(preview) = preview {
                let old_size = preview.size;
                let size = unsafe { DwmQueryThumbnailSourceSize(preview.id) }
                    .map(|s| (s.cx.max(0) as usize, s.cy.max(0) as usize))
                    .unwrap_or_default();
                // DWM keeps a minimized window's last frame, as the taskbar
                // shows. Without one it reports the minimized caption stub,
                // which falls back to the app icon.
                let stub = unsafe { IsIconic(HWND(self.targets[column] as _)) }.as_bool() && size.1 < MIN_ICONIC_FRAME;
                preview.size = if stub { (0, 0) } else { size };
                let width = logic::thumbnail_tile_width(preview.size.0, preview.size.1);
                changed |= old_size != preview.size;
                self.widths[column] = width;
            }
        }
        changed
    }

    /// Positions live images; the popup's layered alpha controls the reveal.
    pub fn place(&mut self, dpi: u32) {
        let scale = dpi as f32 / 96.0;
        for (column, preview) in self.previews.iter().enumerate() {
            let Some(preview) = preview else { continue };
            let [left, top, right, bottom] = logic::thumbnail_preview_rect(&self.grid, column, scale);
            let width = ((right - left) * scale).round() as usize;
            let height = ((bottom - top) * scale).round() as usize;
            let (w, h) = logic::preview_fit(preview.size.0, preview.size.1, width, height);
            let x = (left * scale).round() as i32 + (width - w) as i32 / 2;
            let y = (top * scale).round() as i32 + (height - h) as i32 / 2;
            let properties = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT {
                    left: x,
                    top: y,
                    right: x + w as i32,
                    bottom: y + h as i32,
                },
                opacity: 255,
                fVisible: BOOL::from(column < self.visible && w > 0 && h > 0),
                fSourceClientAreaOnly: BOOL(0),
                ..Default::default()
            };
            let _ = unsafe { DwmUpdateThumbnailProperties(preview.id, &properties) };
        }
    }
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        self.close();
    }
}

/// The transparent Chromium signal has no rendering or input of its own.
unsafe extern "system" fn signal_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

//! Where a window's picture is drawn, and how it reaches the screen.
//!
//! Windows shows a resized window a frame before what was drawn for its new
//! size, whichever way it was drawn: every edge that grew is bare blur for
//! that frame. A layered window takes its place, size and picture in one call,
//! so the window that morphs between the dock and the launcher is one.
use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, Result};

thread_local! {
    /// The layered window, and where its next picture puts it.
    static LAYERED: Cell<(isize, Option<RECT>)> = const { Cell::new((0, None)) };
}

/// Makes `hwnd` the layered window.
pub fn adopt(hwnd: HWND) {
    LAYERED.set((hwnd.0 as isize, None));
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED.0 as isize);
    }
}

fn layered(hwnd: HWND) -> bool {
    LAYERED.get().0 == hwnd.0 as isize
}

/// Moves and sizes `hwnd` along with its next picture. False for a window
/// that cannot, which is to be placed the usual way.
pub fn place_with_picture(hwnd: HWND, rect: RECT) -> bool {
    let ours = layered(hwnd);
    if ours {
        LAYERED.set((hwnd.0 as isize, Some(rect)));
    }
    ours
}

/// Forgets a place no picture has taken `hwnd` to. Returns whether there was one.
pub fn forget_place(hwnd: HWND) -> bool {
    layered(hwnd) && LAYERED.replace((hwnd.0 as isize, None)).1.is_some()
}

/// The size of `hwnd`'s next picture.
pub fn size(hwnd: HWND) -> Result<D2D_SIZE_U> {
    let mut rect = RECT::default();
    match LAYERED.get() {
        (window, Some(place)) if window == hwnd.0 as isize => rect = place,
        _ => unsafe { GetClientRect(hwnd, &mut rect)? },
    }
    Ok(D2D_SIZE_U {
        width: (rect.right - rect.left).max(1) as u32,
        height: (rect.bottom - rect.top).max(1) as u32,
    })
}

/// What a surface is cleared with for `fill`. Where a layered window is fully
/// clear, clicks go through it.
pub fn clear_color(hwnd: HWND, fill: D2D1_COLOR_F) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        a: if layered(hwnd) { fill.a.max(1.0 / 255.0) } else { fill.a },
        ..fill
    }
}

pub enum Surface {
    Window(ID2D1HwndRenderTarget),
    Layered {
        rt: ID2D1DCRenderTarget,
        picture: Option<Picture>,
        size: D2D_SIZE_U,
    },
}

impl Surface {
    /// A software target: at these sizes it takes about 1 ms per frame, and
    /// avoiding the GPU driver saves about 30 MB of private memory.
    pub fn new(factory: &ID2D1Factory, hwnd: HWND) -> Result<Self> {
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            ..Default::default()
        };
        let size = size(hwnd)?;
        unsafe {
            if layered(hwnd) {
                return Ok(Self::Layered {
                    rt: factory.CreateDCRenderTarget(&properties)?,
                    picture: None,
                    size,
                });
            }
            Ok(Self::Window(factory.CreateHwndRenderTarget(
                &properties,
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: size,
                    presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                },
            )?))
        }
    }

    pub fn target(&self) -> Result<ID2D1RenderTarget> {
        match self {
            Self::Window(rt) => rt.cast(),
            Self::Layered { rt, .. } => rt.cast(),
        }
    }

    pub fn resize(&mut self, to: D2D_SIZE_U) -> Result<()> {
        match self {
            Self::Window(rt) => unsafe {
                if rt.GetPixelSize() != to {
                    rt.Resize(&to)?;
                }
            },
            Self::Layered { size, .. } => *size = to,
        }
        Ok(())
    }

    /// Begins a picture, at the size last given.
    pub fn begin(&mut self) -> Result<()> {
        unsafe {
            match self {
                Self::Window(rt) => rt.BeginDraw(),
                Self::Layered { rt, picture, size } => {
                    let fits = picture.as_ref().is_some_and(|picture| picture.suits(*size));
                    if !fits {
                        *picture = None;
                        *picture = Some(Picture::new(*size)?);
                    }
                    let Some(picture) = picture else { return Ok(()) };
                    let whole = RECT {
                        right: size.width as i32,
                        bottom: size.height as i32,
                        ..Default::default()
                    };
                    rt.BindDC(picture.memory, &whole)?;
                    rt.BeginDraw();
                }
            }
        }
        Ok(())
    }

    /// Ends the picture and shows it on `hwnd`.
    pub fn end(&mut self, hwnd: HWND) -> Result<()> {
        unsafe {
            match self {
                Self::Window(rt) => rt.EndDraw(None, None),
                Self::Layered { rt, picture, size } => {
                    rt.EndDraw(None, None)?;
                    let Some(picture) = picture else { return Ok(()) };
                    let place = LAYERED.replace((hwnd.0 as isize, None)).1;
                    let corner = place.map(|at| POINT { x: at.left, y: at.top });
                    UpdateLayeredWindow(
                        hwnd,
                        None,
                        corner.as_ref().map(std::ptr::from_ref),
                        Some(&SIZE {
                            cx: size.width as i32,
                            cy: size.height as i32,
                        }),
                        Some(picture.memory),
                        Some(&POINT::default()),
                        COLORREF(0),
                        Some(&BLENDFUNCTION {
                            BlendOp: AC_SRC_OVER as u8,
                            SourceConstantAlpha: 255,
                            AlphaFormat: AC_SRC_ALPHA as u8,
                            ..Default::default()
                        }),
                        ULW_ALPHA,
                    )
                }
            }
        }
    }
}

/// The pixels of a layered window.
pub struct Picture {
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    width: u32,
    height: u32,
}

impl Picture {
    /// Room to grow in, so a morph does not make a new one every frame.
    const STEP: u32 = 256;

    fn new(size: D2D_SIZE_U) -> Result<Self> {
        let (width, height) = (
            size.width.next_multiple_of(Self::STEP),
            size.height.next_multiple_of(Self::STEP),
        );
        unsafe {
            let memory = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => Ok(Self {
                    memory,
                    bitmap,
                    previous: SelectObject(memory, bitmap.into()),
                    width,
                    height,
                }),
                Err(error) => {
                    let _ = DeleteDC(memory);
                    Err(error)
                }
            }
        }
    }

    /// Whether `size` fits without wasting most of it.
    fn suits(&self, size: D2D_SIZE_U) -> bool {
        let least = size.width.next_multiple_of(Self::STEP) * size.height.next_multiple_of(Self::STEP);
        size.width <= self.width && size.height <= self.height && self.width * self.height <= least * 2
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.memory, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.memory);
        }
    }
}

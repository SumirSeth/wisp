//! Rounded dock material and Direct2D content in a Win32 composition target.

#[path = "glass/effects.rs"]
mod effects;
#[path = "glass/shadow.rs"]
mod shadow;

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use windows::Graphics::{DirectX::*, SizeInt32};
use windows::System::{DispatcherQueue, DispatcherQueueController};
use windows::UI::{Color, Composition::*};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    Direct3D::*,
    Direct3D11::*,
    Dwm::*,
    Dxgi::{Common::*, IDXGIDevice},
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::{Composition::*, *};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Interface, Result};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::theme::Palette;

/// A 12-DIP corner on the 56-DIP dock, scaling with its size.
pub const RADIUS_RATIO: f32 = 12.0 / 56.0;

thread_local! {
    static FACTORY: OnceCell<ID2D1Factory1> = const { OnceCell::new() };
    static CONTEXT: RefCell<Option<Result<Context>>> = const { RefCell::new(None) };
    static QUEUE: RefCell<Option<DispatcherQueueController>> = const { RefCell::new(None) };
    static WINDOWS: RefCell<HashMap<isize, GlassWindow>> = RefCell::new(HashMap::new());
}

pub fn factory() -> Result<ID2D1Factory1> {
    FACTORY.with(|slot| {
        if let Some(factory) = slot.get() {
            return Ok(factory.clone());
        }
        let factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        Ok(slot.get_or_init(|| factory).clone())
    })
}

struct Context {
    compositor: Compositor,
    d2d: ID2D1Device,
    graphics: CompositionGraphicsDevice,
    host: Option<CompositionBrush>,
}

impl Context {
    fn new() -> Result<Self> {
        if DispatcherQueue::GetForCurrentThread().is_err() {
            let queue = unsafe {
                CreateDispatcherQueueController(DispatcherQueueOptions {
                    dwSize: size_of::<DispatcherQueueOptions>() as u32,
                    threadType: DQTYPE_THREAD_CURRENT,
                    apartmentType: DQTAT_COM_NONE,
                })?
            };
            QUEUE.with(|slot| *slot.borrow_mut() = Some(queue));
        }
        let compositor = Compositor::new()?;
        let mut device = None;
        let create = |driver, device: &mut Option<ID3D11Device>| unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(device),
                None,
                None,
            )
        };
        if create(D3D_DRIVER_TYPE_HARDWARE, &mut device).is_err() {
            create(D3D_DRIVER_TYPE_WARP, &mut device)?;
        }
        let dxgi = device.ok_or_else(|| Error::from(E_FAIL))?.cast::<IDXGIDevice>()?;
        let d2d = unsafe { factory()?.CreateDevice(&dxgi)? };
        let graphics = unsafe { compositor.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&d2d)? };
        let host = effects::frost(&compositor).ok();
        Ok(Self {
            compositor,
            d2d,
            graphics,
            host,
        })
    }
}

struct GlassWindow {
    hwnd: HWND,
    target: Desktop::DesktopWindowTarget,
    root: ContainerVisual,
    backdrop: SpriteVisual,
    tint: CompositionColorBrush,
    clip: CompositionRoundedRectangleGeometry,
    outline: CompositionRoundedRectangleGeometry,
    rim_stops: [CompositionColorGradientStop; 2],
    surface: ICompositionDrawingSurfaceInterop,
    rt: ID2D1DeviceContext,
    bitmap: Option<ID2D1Bitmap1>,
    size: D2D_SIZE_U,
    expanded: f32,
    radius_px: f32,
    dpi: u32,
    dark: bool,
    saved_style: isize,
    shadow: Option<shadow::Shadow>,
}

impl GlassWindow {
    fn new(hwnd: HWND, cx: &Context) -> Result<Self> {
        let c = &cx.compositor;
        let target = unsafe {
            c.cast::<ICompositorDesktopInterop>()?
                .CreateDesktopWindowTarget(hwnd, true)?
        };
        let root = c.CreateContainerVisual()?;
        let body = c.CreateContainerVisual()?;
        let clip = c.CreateRoundedRectangleGeometry()?;
        body.SetClip(&c.CreateGeometricClipWithGeometry(&clip)?)?;

        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let tint_visual = c.CreateSpriteVisual()?;
        tint_visual.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let tint = c.CreateColorBrush()?;
        tint_visual.SetBrush(&tint)?;

        let buffer = cx.graphics.CreateDrawingSurface2(
            SizeInt32 { Width: 1, Height: 1 },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let content = c.CreateSpriteVisual()?;
        content.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let brush = c.CreateSurfaceBrushWithSurface(&buffer)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        content.SetBrush(&brush)?;

        let outline = c.CreateRoundedRectangleGeometry()?;
        let shape = c.CreateSpriteShapeWithGeometry(&outline)?;
        let (rim, rim_stops) = rim_gradient(c)?;
        shape.SetStrokeThickness(1.0)?;
        shape.SetStrokeBrush(&rim)?;
        let border = c.CreateShapeVisual()?;
        border.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        border.Shapes()?.Append(&shape)?;

        let layers = body.Children()?;
        layers.InsertAtTop(&backdrop)?;
        layers.InsertAtTop(&tint_visual)?;
        layers.InsertAtTop(&content)?;
        let scene = root.Children()?;
        scene.InsertAtTop(&body)?;
        // Rim and clip share physical-pixel bounds. Keeping the inset stroke
        // outside the clip's subtree avoids applying corner coverage twice.
        scene.InsertAtTop(&border)?;
        body.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let rt = unsafe { cx.d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
        unsafe {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        let surface = buffer.cast()?;
        let saved_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        target.SetRoot(&root)?;
        Ok(Self {
            hwnd,
            target,
            root,
            backdrop,
            tint,
            clip,
            outline,
            rim_stops,
            surface,
            rt,
            bitmap: None,
            size: D2D_SIZE_U::default(),
            expanded: -1.0,
            radius_px: 0.0,
            dpi: 0,
            dark: false,
            saved_style,
            shadow: shadow::Shadow::new(c).ok(),
        })
    }

    fn material(&mut self, cx: &Context, palette: &Palette, translucency: bool) -> Result<()> {
        let dark = palette.text.r > 0.5;
        if self.dark != dark {
            self.dark = dark;
            self.expanded = -1.0;
        }
        let enabled = i32::from(translucency && cx.host.is_some());
        let available = unsafe { set_attribute(self.hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, enabled).is_ok() };
        let host = cx.host.as_ref().filter(|_| enabled != 0 && available);
        self.backdrop.SetIsVisible(host.is_some())?;
        if let Some(brush) = host {
            self.backdrop.SetBrush(brush)?;
        }
        let color = palette.background;
        self.tint.SetColor(Color {
            A: if host.is_some() { byte(color.a) } else { 255 },
            R: byte(color.r),
            G: byte(color.g),
            B: byte(color.b),
        })?;
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32, dpi: u32, morph: Option<(f32, f32)>) -> Result<()> {
        let short = width.min(height) as f32;
        let (radius, expanded) = morph.map_or((short * RADIUS_RATIO, 0.0), |(dip, expanded)| {
            (dip * dpi as f32 / 96.0, expanded)
        });
        let radius = radius.min(short / 2.0);
        if self.expanded != expanded {
            let dock_alpha = if self.dark { [53.0, 18.0] } else { [148.0, 62.0] };
            for (stop, alpha) in self.rim_stops.iter().zip(dock_alpha) {
                let rgba = |dock: f32, launcher: f32| (dock + (launcher - dock) * expanded) as u8;
                let channel = rgba(255.0, if self.dark { 255.0 } else { 0.0 });
                stop.SetColor(Color {
                    A: rgba(alpha, if self.dark { 36.0 } else { 31.0 }),
                    R: channel,
                    G: channel,
                    B: channel,
                })?;
            }
            self.expanded = expanded;
        }
        let size_changed = self.size.width != width || self.size.height != height || self.bitmap.is_none();
        let shape_changed = size_changed || self.radius_px != radius || self.dpi != dpi;
        if size_changed {
            let size = D2D_SIZE_U { width, height };
            unsafe {
                let bitmap = self.rt.CreateBitmap(
                    size,
                    None,
                    0,
                    &D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                        ..Default::default()
                    },
                )?;
                self.surface.Resize(SIZE {
                    cx: width as i32,
                    cy: height as i32,
                })?;
                self.rt.SetTarget(&bitmap);
                self.bitmap = Some(bitmap);
            }
            self.size = size;
        }
        if shape_changed {
            let (width, height) = (width as f32, height as f32);
            self.root.SetSize(xy(width, height))?;
            self.clip.SetSize(xy(width, height))?;
            self.clip.SetCornerRadius(xy(radius, radius))?;
            // The DesktopWindowTarget's units are physical pixels. The
            // stroke occupies the first pixel inside each straight edge.
            self.outline.SetOffset(xy(0.5, 0.5))?;
            self.outline
                .SetSize(xy((width - 1.0).max(0.0), (height - 1.0).max(0.0)))?;
            let centerline_radius = (radius - 0.5).max(0.0);
            self.outline.SetCornerRadius(xy(centerline_radius, centerline_radius))?;
            self.radius_px = radius;
        }
        if shape_changed
            && let Some(shadow) = &mut self.shadow
            && shadow
                .resize(self.size, radius, dpi)
                .and_then(|()| shadow.follow(self.hwnd))
                .is_err()
        {
            self.shadow = None;
        }
        if self.dpi != dpi {
            unsafe {
                self.rt.SetDpi(dpi as f32, dpi as f32);
            }
            self.dpi = dpi;
        }
        Ok(())
    }

    fn present(&self) -> Result<()> {
        let Some(bitmap) = &self.bitmap else { return Ok(()) };
        // The old layout renders in window-local DIPs into a stable target.
        // The compositor's temporary atlas context is used only for this copy.
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            let bounds = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: self.size.width as f32,
                bottom: self.size.height as f32,
            };
            dc.PushAxisAlignedClip(&bounds, D2D1_ANTIALIAS_MODE_ALIASED);
            dc.Clear(None);
            dc.DrawBitmap(
                bitmap,
                Some(&bounds),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
                None,
            );
            dc.PopAxisAlignedClip();
            self.surface.EndDraw()
        }
    }
}

fn xy(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn byte(channel: f32) -> u8 {
    (channel.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rim_white(alpha: u8) -> Color {
    Color {
        A: alpha,
        R: 255,
        G: 255,
        B: 255,
    }
}

fn rim_gradient(c: &Compositor) -> Result<(CompositionLinearGradientBrush, [CompositionColorGradientStop; 2])> {
    let brush = c.CreateLinearGradientBrush()?;
    brush.SetMappingMode(CompositionMappingMode::Relative)?;
    brush.SetStartPoint(xy(0.0, 0.0))?;
    brush.SetEndPoint(xy(0.0, 1.0))?;
    let stops = [
        c.CreateColorGradientStopWithOffsetAndColor(0.0, rim_white(0))?,
        c.CreateColorGradientStopWithOffsetAndColor(1.0, rim_white(0))?,
    ];
    let list = brush.ColorStops()?;
    for stop in &stops {
        list.Append(stop)?;
    }
    Ok((brush, stops))
}

unsafe fn set_attribute(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: i32) -> Result<()> {
    unsafe { DwmSetWindowAttribute(hwnd, attribute, (&raw const value).cast(), 4) }
}

pub fn configure(hwnd: HWND, palette: &Palette, translucency: bool) -> Result<()> {
    let saved = CONTEXT.with(|once| {
        let mut slot = once.borrow_mut();
        let context = slot.get_or_insert_with(Context::new).as_ref().map_err(Clone::clone)?;
        let key = hwnd.0 as isize;
        WINDOWS.with(|windows| -> Result<Option<isize>> {
            let mut windows = windows.borrow_mut();
            if let Some(window) = windows.get_mut(&key) {
                window.material(context, palette, translucency)?;
                return Ok(None);
            }
            let mut window = GlassWindow::new(hwnd, context)?;
            window.material(context, palette, translucency)?;
            let saved_style = window.saved_style;
            windows.insert(key, window);
            Ok(Some(saved_style))
        })
    })?;
    unsafe {
        let _ = set_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0);
        if let Some(style) = saved {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_NOREDIRECTIONBITMAP.0 as isize);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE,
            );
        }
    }
    Ok(())
}

pub fn clear(hwnd: HWND) {
    let window = WINDOWS.with(|windows| windows.borrow_mut().remove(&(hwnd.0 as isize)));
    if let Some(window) = window {
        let _ = window.target.SetRoot(None::<&Visual>);
        unsafe {
            let disabled = 0i32;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&raw const disabled).cast(), 4);
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                (style & !(WS_EX_NOREDIRECTIONBITMAP.0 as isize))
                    | (window.saved_style & WS_EX_NOREDIRECTIONBITMAP.0 as isize),
            );
        }
    }
}

pub fn active(hwnd: HWND) -> bool {
    WINDOWS.with(|windows| windows.borrow().contains_key(&(hwnd.0 as isize)))
}

pub fn render_target(hwnd: HWND, dpi: u32, morph: Option<(f32, f32)>) -> Result<Option<ID2D1RenderTarget>> {
    WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let Some(window) = windows.get_mut(&(hwnd.0 as isize)) else {
            return Ok(None);
        };
        let mut rect = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut rect)?;
        }
        window.resize(rect.right.max(1) as u32, rect.bottom.max(1) as u32, dpi, morph)?;
        Ok(Some(window.rt.cast()?))
    })
}

pub fn present(hwnd: HWND) -> Result<()> {
    WINDOWS.with(|windows| {
        windows
            .borrow()
            .get(&(hwnd.0 as isize))
            .map_or(Ok(()), GlassWindow::present)
    })
}

pub fn window_moved(hwnd: HWND) {
    WINDOWS.with(|windows| {
        if let Ok(windows) = windows.try_borrow()
            && let Some(shadow) = windows
                .get(&(hwnd.0 as isize))
                .and_then(|window| window.shadow.as_ref())
        {
            let _ = shadow.follow(hwnd);
        }
    });
}

fn hit_corner(hwnd: HWND, coord: LPARAM) -> bool {
    WINDOWS.with(|windows| {
        let Ok(windows) = windows.try_borrow() else {
            return false;
        };
        let Some(window) = windows.get(&(hwnd.0 as isize)) else {
            return false;
        };
        let mut point = POINT {
            x: coord.0 as i16 as i32,
            y: (coord.0 >> 16) as i16 as i32,
        };
        if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
            return false;
        }
        let radius = window.radius_px;
        let x = point.x as f32 + 0.5;
        let y = point.y as f32 + 0.5;
        let dx = (radius - x).max(x - (window.size.width as f32 - radius)).max(0.0);
        let dy = (radius - y).max(y - (window.size.height as f32 - radius)).max(0.0);
        dx * dx + dy * dy > radius * radius
    })
}

pub fn hit_test(hwnd: HWND, position: LPARAM) -> LRESULT {
    LRESULT(if hit_corner(hwnd, position) {
        HTTRANSPARENT as isize
    } else {
        HTCLIENT as isize
    })
}

/// Release the visual tree before draining the queue, while COM is still live.
pub fn shutdown() -> Result<()> {
    WINDOWS.with(|windows| windows.borrow_mut().clear());
    if let Some(Ok(Context {
        compositor,
        d2d,
        graphics,
        host,
    })) = CONTEXT.with(|context| context.borrow_mut().take())
    {
        drop((d2d, graphics, host));
        let _ = compositor.Close();
    }
    let Some(queue) = QUEUE.with(|queue| queue.borrow_mut().take()) else {
        return Ok(());
    };
    let action = queue.ShutdownQueueAsync()?;
    let thread = unsafe { GetCurrentThreadId() };
    action.SetCompleted(&windows_future::AsyncActionCompletedHandler::new(move |_, _| unsafe {
        PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0))
    }))?;
    let mut msg = MSG::default();
    while action.Status()? == windows_future::AsyncStatus::Started {
        unsafe {
            // A completion message wakes GetMessage even if no windows remain.
            if GetMessageW(&mut msg, None, 0, 0).0 < 0 {
                return Err(Error::from_thread());
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    action.GetResults()
}

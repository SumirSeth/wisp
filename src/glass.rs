//! Rounded surface material and Direct2D content in a Win32 composition target.

#[path = "glass/shadow.rs"]
mod shadow;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use windows::Graphics::{DirectX::*, SizeInt32};
use windows::System::{DispatcherQueue, DispatcherQueueController};
use windows::UI::{Color, Composition::*};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, ScreenToClient, SetWindowRgn};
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

pub const RADIUS: f32 = 12.0;

thread_local! {
    static FACTORY: OnceCell<ID2D1Factory1> = const { OnceCell::new() };
    static CONTEXT: RefCell<Option<Result<Context>>> = const { RefCell::new(None) };
    static QUEUE: RefCell<Option<DispatcherQueueController>> = const { RefCell::new(None) };
    static WINDOWS: RefCell<HashMap<isize, GlassWindow>> = RefCell::new(HashMap::new());
    static REGIONS: RefCell<HashMap<isize, (i32, i32, i32)>> = RefCell::new(HashMap::new());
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
    rt: ID2D1DeviceContext,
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
        // Like the software render targets elsewhere: a GPU device would map
        // the driver's working memory into Wisp for a few small surfaces.
        if create(D3D_DRIVER_TYPE_WARP, &mut device).is_err() {
            create(D3D_DRIVER_TYPE_HARDWARE, &mut device)?;
        }
        let dxgi = device.ok_or_else(|| Error::from(E_FAIL))?.cast::<IDXGIDevice>()?;
        let d2d = unsafe { factory()?.CreateDevice(&dxgi)? };
        let rt = unsafe { d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
        unsafe { rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
        let graphics = unsafe { compositor.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&d2d)? };
        let host = compositor.CreateHostBackdropBrush().and_then(|brush| brush.cast()).ok();
        Ok(Self {
            compositor,
            d2d,
            rt,
            graphics,
            host,
        })
    }
}

struct GlassWindow {
    hwnd: HWND,
    target: Desktop::DesktopWindowTarget,
    root: ContainerVisual,
    /// The plate and its rim. At rest they fill the window. During a morph the
    /// window stays put around both ends and only these move, in step with
    /// what they show; see [`set_layout`].
    body: ContainerVisual,
    border: ShapeVisual,
    backdrop: SpriteVisual,
    acrylic_tint: SpriteVisual,
    tint: CompositionColorBrush,
    clip: CompositionRoundedRectangleGeometry,
    outline: CompositionRoundedRectangleGeometry,
    rim_stops: [CompositionColorGradientStop; 2],
    surface: ICompositionDrawingSurfaceInterop,
    rt: ID2D1DeviceContext,
    bitmap: Option<ID2D1Bitmap1>,
    size: D2D_SIZE_U,
    /// Set during a morph: the body's own size, smaller than the window.
    frame: Option<D2D_SIZE_U>,
    anchor: Vector2,
    offset: Vector2,
    /// The body's top-left corner in the window, in pixels.
    origin: (i32, i32),
    window: D2D_SIZE_U,
    /// The window size the last picture was drawn for.
    presented: Cell<D2D_SIZE_U>,
    /// The drawing surface only grows, so a resizing window doesn't
    /// reallocate it every frame. Only its top-left `size` is shown.
    capacity: D2D_SIZE_U,
    radius_px: f32,
    dpi: u32,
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
        // The root follows the window's size as Windows composes it, so the
        // anchored plate stays put even when a resize and its frame arrive
        // in different compositor frames.
        root.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let body = c.CreateContainerVisual()?;
        let clip = c.CreateRoundedRectangleGeometry()?;
        body.SetClip(&c.CreateGeometricClipWithGeometry(&clip)?)?;

        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let acrylic_tint = c.CreateSpriteVisual()?;
        acrylic_tint.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        // The legacy blur-behind used flags=0, so Windows ignored its
        // GradientColor. Match its effective neutral shading over the host blur.
        acrylic_tint.SetBrush(&c.CreateColorBrushWithColor(Color {
            A: 22,
            R: 0,
            G: 0,
            B: 0,
        })?)?;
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
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        content.SetBrush(&brush)?;

        let outline = c.CreateRoundedRectangleGeometry()?;
        let shape = c.CreateSpriteShapeWithGeometry(&outline)?;
        let (rim, rim_stops) = rim_gradient(c)?;
        shape.SetStrokeThickness(1.0)?;
        shape.SetStrokeBrush(&rim)?;
        let border = c.CreateShapeVisual()?;
        border.Shapes()?.Append(&shape)?;

        let layers = body.Children()?;
        layers.InsertAtTop(&backdrop)?;
        layers.InsertAtTop(&acrylic_tint)?;
        layers.InsertAtTop(&tint_visual)?;
        layers.InsertAtTop(&content)?;
        let scene = root.Children()?;
        scene.InsertAtTop(&body)?;
        // Rim and clip share physical-pixel bounds. Keeping the inset stroke
        // outside the clip's subtree avoids applying corner coverage twice.
        scene.InsertAtTop(&border)?;
        let surface = buffer.cast()?;
        let saved_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        target.SetRoot(&root)?;
        Ok(Self {
            hwnd,
            target,
            root,
            body,
            border,
            backdrop,
            acrylic_tint,
            tint,
            clip,
            outline,
            rim_stops,
            surface,
            rt: cx.rt.clone(),
            bitmap: None,
            size: D2D_SIZE_U::default(),
            frame: None,
            anchor: xy(0.0, 0.0),
            offset: xy(0.0, 0.0),
            origin: (0, 0),
            window: D2D_SIZE_U::default(),
            presented: Cell::new(D2D_SIZE_U::default()),
            capacity: D2D_SIZE_U::default(),
            radius_px: 0.0,
            dpi: 0,
            saved_style,
            shadow: shadow::Shadow::new(c).ok(),
        })
    }

    fn material(&mut self, cx: &Context, palette: &Palette, translucency: bool) -> Result<()> {
        for (stop, alpha) in self.rim_stops.iter().zip(rim_alpha(palette)) {
            stop.SetColor(rim_white(alpha))?;
        }
        let enabled = i32::from(translucency && cx.host.is_some());
        let available = unsafe { set_attribute(self.hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, enabled).is_ok() };
        let host = cx.host.as_ref().filter(|_| enabled != 0 && available);
        self.backdrop.SetIsVisible(host.is_some())?;
        self.acrylic_tint.SetIsVisible(host.is_some())?;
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

    fn resize(&mut self, window: D2D_SIZE_U, dpi: u32) -> Result<()> {
        let D2D_SIZE_U { width, height } = self.frame.unwrap_or(window);
        let short = width.min(height) as f32;
        let radius = (RADIUS * dpi as f32 / 96.0).min(short / 2.0);
        let origin = (
            (self.anchor.X * (window.width as f32 - width as f32) + self.offset.X).round() as i32,
            (self.anchor.Y * (window.height as f32 - height as f32) + self.offset.Y).round() as i32,
        );
        let size_changed = self.size.width != width || self.size.height != height || self.bitmap.is_none();
        let shape_changed = size_changed || self.radius_px != radius || self.dpi != dpi;
        let placed = shape_changed || self.origin != origin || self.window != window;
        self.origin = origin;
        self.window = window;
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
                if width > self.capacity.width || height > self.capacity.height {
                    self.capacity = D2D_SIZE_U {
                        width: width.max(self.capacity.width),
                        height: height.max(self.capacity.height),
                    };
                    self.surface.Resize(SIZE {
                        cx: self.capacity.width as i32,
                        cy: self.capacity.height as i32,
                    })?;
                }
                self.bitmap = Some(bitmap);
            }
            self.size = size;
        }
        if shape_changed {
            let (width, height) = (width as f32, height as f32);
            self.body.SetSize(xy(width, height))?;
            self.border.SetSize(xy(width, height))?;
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
        if placed
            && let Some(shadow) = &mut self.shadow
            && shadow
                .resize(self.size, origin, window, radius, dpi)
                .and_then(|()| shadow.follow(self.hwnd))
                .is_err()
        {
            self.shadow = None;
        }
        self.dpi = dpi;
        Ok(())
    }

    fn present(&self) -> Result<()> {
        let Some(bitmap) = &self.bitmap else { return Ok(()) };
        // The old layout renders in window-local DIPs into a stable target.
        // The compositor's temporary atlas context is used only for this copy.
        unsafe {
            let mut offset = POINT::default();
            let shown = RECT {
                left: 0,
                top: 0,
                right: self.size.width as i32,
                bottom: self.size.height as i32,
            };
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(Some(&shown), &mut offset)?;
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
            self.surface.EndDraw()?;
        }
        self.presented.set(self.window);
        // A hidden window shows its new picture once it is shown.
        if unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            self.show(true)?;
        }
        Ok(())
    }

    fn show(&self, shown: bool) -> Result<()> {
        if let Some(shadow) = &self.shadow {
            shadow.show(shown)?;
        }
        self.root.SetIsVisible(shown)
    }

    fn layout(&mut self, anchor: Vector2, offset: Vector2, frame: Option<D2D_SIZE_U>) -> Result<()> {
        self.anchor = anchor;
        self.offset = offset;
        self.frame = frame;
        let relative = Vector3 {
            X: anchor.X,
            Y: anchor.Y,
            Z: 0.0,
        };
        let offset = Vector3 {
            X: offset.X,
            Y: offset.Y,
            Z: 0.0,
        };
        for visual in [self.body.cast::<Visual>()?, self.border.cast()?] {
            visual.SetAnchorPoint(anchor)?;
            visual.SetRelativeOffsetAdjustment(relative)?;
            visual.SetOffset(offset)?;
        }
        if let Some(shadow) = &mut self.shadow {
            shadow.place(anchor, offset)?;
        }
        Ok(())
    }
}

impl Drop for GlassWindow {
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None::<&Visual>);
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

pub fn rim_alpha(palette: &Palette) -> [u8; 2] {
    if palette.text.r > 0.5 { [53, 18] } else { [148, 62] }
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

/// The extended style a window that will hold a rounded surface is created
/// with. Windows only drops a window's own bitmap at creation: added later,
/// the bitmap stays behind the surface, and shows wherever the surface
/// doesn't cover the window, such as around a morph.
pub fn window_style() -> WINDOW_EX_STYLE {
    let available = CONTEXT.with(|once| once.borrow_mut().get_or_insert_with(Context::new).is_ok());
    if available {
        WS_EX_NOREDIRECTIONBITMAP
    } else {
        WINDOW_EX_STYLE(0)
    }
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
    if let Some(style) = saved {
        unsafe {
            clear_region(hwnd);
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
    clear_region(hwnd);
    let window = WINDOWS.with(|windows| windows.borrow_mut().remove(&(hwnd.0 as isize)));
    if let Some(window) = window {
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

pub fn disable_system_outline(hwnd: HWND) {
    unsafe {
        let _ = set_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0);
        let _ = set_attribute(hwnd, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE as i32);
    }
}

pub fn render_target(hwnd: HWND, dpi: u32) -> Result<Option<ID2D1RenderTarget>> {
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect)? };
    let width = rect.right.max(1);
    let height = rect.bottom.max(1);
    let target = WINDOWS.with(|windows| -> Result<_> {
        let mut windows = windows.borrow_mut();
        let Some(window) = windows.get_mut(&(hwnd.0 as isize)) else {
            return Ok(None);
        };
        window.resize(
            D2D_SIZE_U {
                width: width as u32,
                height: height as u32,
            },
            dpi,
        )?;
        unsafe {
            window.rt.SetTarget(window.bitmap.as_ref().unwrap());
            window.rt.SetDpi(dpi as f32, dpi as f32);
        }
        Ok(Some(window.rt.cast()?))
    })?;
    if target.is_none() {
        round_region(hwnd, width, height, dpi);
    }
    Ok(target)
}

fn clear_region(hwnd: HWND) {
    if REGIONS.with(|regions| regions.borrow_mut().remove(&(hwnd.0 as isize)).is_some()) {
        unsafe { SetWindowRgn(hwnd, None, false) };
    }
}

fn round_region(hwnd: HWND, width: i32, height: i32, dpi: u32) {
    let diameter = ((2.0 * RADIUS * dpi as f32 / 96.0).round() as i32).min(width.min(height));
    let shape = (width, height, diameter);
    let key = hwnd.0 as isize;
    if REGIONS.with(|regions| regions.borrow().get(&key) == Some(&shape)) {
        return;
    }
    unsafe {
        let region = CreateRoundRectRgn(0, 0, width, height, diameter, diameter);
        if !region.is_invalid() {
            // Cache first because SetWindowRgn sends synchronous position messages.
            REGIONS.with(|regions| regions.borrow_mut().insert(key, shape));
            if SetWindowRgn(hwnd, Some(region), false) == 0 {
                let _ = DeleteObject(region.into());
                REGIONS.with(|regions| regions.borrow_mut().remove(&key));
            }
        }
    }
}

/// Fades the plate and its separate shadow together for thumbnail popups.
pub fn set_opacity(hwnd: HWND, amount: f32) -> bool {
    WINDOWS.with(|windows| {
        let windows = windows.borrow();
        let Some(window) = windows.get(&(hwnd.0 as isize)) else {
            return false;
        };
        let _ = window.root.SetOpacity(amount);
        if let Some(shadow) = &window.shadow {
            shadow.set_opacity(amount);
        }
        true
    })
}

pub fn active(hwnd: HWND) -> bool {
    WINDOWS.with(|windows| windows.borrow().contains_key(&(hwnd.0 as isize)))
}

pub fn present(hwnd: HWND) -> Result<()> {
    WINDOWS.with(|windows| {
        windows.borrow().get(&(hwnd.0 as isize)).map_or(Ok(()), |window| {
            unsafe { window.rt.SetTarget(None::<&ID2D1Image>) };
            window.present()
        })
    })
}

/// Follows `WM_WINDOWPOSCHANGED`. A hidden window drops its picture, so when
/// it is shown again it shows nothing until its next frame, never the last
/// one it had: that frame reaches the compositor after the window does.
pub fn window_moved(hwnd: HWND, position: LPARAM) {
    // SAFETY: WM_WINDOWPOSCHANGED's lParam points at a WINDOWPOS (or is null
    // where a caller has none).
    let flags =
        unsafe { (position.0 as *const WINDOWPOS).as_ref() }.map_or(SET_WINDOW_POS_FLAGS(0), |position| position.flags);
    WINDOWS.with(|windows| {
        if let Ok(windows) = windows.try_borrow()
            && let Some(window) = windows.get(&(hwnd.0 as isize))
        {
            if flags.contains(SWP_HIDEWINDOW) {
                let _ = window.show(false);
            }
            // The last picture still fits a window shown at the same size,
            // like the dock sliding back in. Resized while hidden, it waits
            // for its next frame rather than show the old one.
            if flags.contains(SWP_SHOWWINDOW) {
                let mut rect = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut rect) };
                let size = D2D_SIZE_U {
                    width: rect.right.max(1) as u32,
                    height: rect.bottom.max(1) as u32,
                };
                if window.frame.is_none() && window.presented.get() == size {
                    let _ = window.show(true);
                }
            }
            if let Some(shadow) = &window.shadow {
                let _ = shadow.follow(hwnd);
            }
        }
    });
}

/// Places the body in its window. `anchor` is the point of both, from (0, 0)
/// at the top left to (1, 1) at the bottom right, that coincide, moved by
/// `offset` pixels. Windows can resize the window a frame before or after the
/// compositor shows the body, so the caller picks an anchor that is at the
/// same place in the old window and the new one. `size` is the body's own
/// size during a morph; `None` fills the window.
pub fn set_layout(hwnd: HWND, anchor: (f32, f32), offset: (f32, f32), size: Option<(u32, u32)>) {
    WINDOWS.with(|windows| {
        if let Ok(mut windows) = windows.try_borrow_mut()
            && let Some(window) = windows.get_mut(&(hwnd.0 as isize))
        {
            let _ = window.layout(
                xy(anchor.0, anchor.1),
                xy(offset.0, offset.1),
                size.map(|(width, height)| D2D_SIZE_U { width, height }),
            );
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
        let x = (point.x - window.origin.0) as f32 + 0.5;
        let y = (point.y - window.origin.1) as f32 + 0.5;
        if x < 0.0 || y < 0.0 || x > window.size.width as f32 || y > window.size.height as f32 {
            return true;
        }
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
        rt,
        graphics,
        host,
    })) = CONTEXT.with(|context| context.borrow_mut().take())
    {
        drop((rt, d2d, graphics, host));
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

//! A separate click-through HWND gives the rounded shadow room outside the client rect.

use super::*;
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, ERROR, RGN_DIFF, SetWindowRgn,
};

pub(super) struct Shadow {
    hwnd: HWND,
    target: Desktop::DesktopWindowTarget,
    caster: ShapeVisual,
    geometry: CompositionRoundedRectangleGeometry,
    mask: CompositionVisualSurface,
    sprite: SpriteVisual,
    shadow: DropShadow,
    spread: i32,
    anchor: Vector2,
    offset: Vector3,
}

impl Shadow {
    pub fn new(compositor: &Compositor) -> Result<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                windows::core::w!("Static"),
                windows::core::w!("Wisp surface shadow"),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )?
        };
        match Self::attach(hwnd, compositor) {
            Ok(shadow) => Ok(shadow),
            Err(error) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Err(error)
            }
        }
    }

    fn attach(hwnd: HWND, c: &Compositor) -> Result<Self> {
        let target = unsafe {
            c.cast::<ICompositorDesktopInterop>()?
                .CreateDesktopWindowTarget(hwnd, true)?
        };
        let sprite = c.CreateSpriteVisual()?;
        let caster = c.CreateShapeVisual()?;
        let geometry = c.CreateRoundedRectangleGeometry()?;
        let silhouette = c.CreateSpriteShapeWithGeometry(&geometry)?;
        silhouette.SetFillBrush(&c.CreateColorBrushWithColor(Color {
            A: 255,
            R: 0,
            G: 0,
            B: 0,
        })?)?;
        caster.Shapes()?.Append(&silhouette)?;
        let mask = c.CreateVisualSurface()?;
        mask.SetSourceVisual(&caster)?;
        let mask_brush = c.CreateSurfaceBrushWithSurface(&mask)?;
        let shadow = c.CreateDropShadow()?;
        shadow.SetMask(&mask_brush)?;
        shadow.SetOpacity(0.2)?;
        sprite.SetShadow(&shadow)?;
        // Like the plate, the caster is pinned to the edge that stays put
        // while the window resizes.
        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(xy(1.0, 1.0))?;
        root.Children()?.InsertAtTop(&sprite)?;
        target.SetRoot(&root)?;
        Ok(Self {
            hwnd,
            target,
            caster,
            geometry,
            mask,
            sprite,
            shadow,
            spread: 0,
            anchor: xy(0.0, 0.0),
            offset: Vector3::default(),
        })
    }

    /// `origin` is where the body sits in its window, which is `window` big.
    pub fn resize(
        &mut self,
        size: D2D_SIZE_U,
        origin: (i32, i32),
        window: D2D_SIZE_U,
        radius: f32,
        dpi: u32,
    ) -> Result<()> {
        let scale = dpi as f32 / 96.0;
        self.spread = (28.0 * scale).ceil() as i32;
        let shape = xy(size.width as f32, size.height as f32);
        self.caster.SetSize(shape)?;
        self.mask.SetSourceSize(shape)?;
        self.geometry.SetSize(shape)?;
        self.geometry.SetCornerRadius(xy(radius, radius))?;
        self.sprite.SetSize(shape)?;
        self.place(self.anchor, self.offset)?;
        self.shadow.SetBlurRadius(16.0 * scale)?;
        self.shadow.SetOffset(Vector3 {
            X: 0.0,
            Y: 2.0 * scale,
            Z: 0.0,
        })?;
        // Keep the shadow window out of the host brush's sample under the
        // glass. A small overlap hides the binary region edge behind the
        // antialiased plate. The dock's own HWND never has a window region.
        unsafe {
            let outside = CreateRectRgn(
                0,
                0,
                window.width as i32 + 2 * self.spread,
                window.height as i32 + 2 * self.spread,
            );
            let (left, top) = (origin.0 + self.spread + 1, origin.1 + self.spread + 1);
            let (right, bottom) = (
                origin.0 + self.spread + size.width as i32 - 1,
                origin.1 + self.spread + size.height as i32 - 1,
            );
            let diameter = (2.0 * (radius - 1.0).max(1.0)).round() as i32;
            let body = CreateRoundRectRgn(left, top, right, bottom, diameter, diameter);
            let applied = !outside.is_invalid()
                && !body.is_invalid()
                && CombineRgn(Some(outside), Some(outside), Some(body), RGN_DIFF).0 != ERROR
                && SetWindowRgn(self.hwnd, Some(outside), true) != 0;
            if !body.is_invalid() {
                let _ = DeleteObject(body.into());
            }
            if !applied {
                if !outside.is_invalid() {
                    let _ = DeleteObject(outside.into());
                }
                return Err(windows::core::Error::from_thread());
            }
        }
        Ok(())
    }

    /// Mirrors the body's placement; the shadow's window is `spread` larger
    /// on every side.
    pub fn place(&mut self, anchor: Vector2, offset: Vector3) -> Result<()> {
        self.anchor = anchor;
        self.offset = offset;
        let spread = self.spread as f32;
        let Vector2 { X: x, Y: y } = anchor;
        self.sprite.SetAnchorPoint(anchor)?;
        self.sprite
            .SetRelativeOffsetAdjustment(Vector3 { X: x, Y: y, Z: 0.0 })?;
        self.sprite.SetOffset(Vector3 {
            X: spread * (1.0 - 2.0 * x) + offset.X,
            Y: spread * (1.0 - 2.0 * y) + offset.Y,
            Z: 0.0,
        })
    }

    pub fn show(&self, shown: bool) -> Result<()> {
        self.sprite.SetIsVisible(shown)
    }

    pub fn follow(&self, owner: HWND) -> Result<()> {
        unsafe {
            if !IsWindowVisible(owner).as_bool() || self.spread == 0 {
                if IsWindowVisible(self.hwnd).as_bool() {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                return Ok(());
            }
            let mut owner_rect = RECT::default();
            GetWindowRect(owner, &mut owner_rect)?;
            let spread = self.spread;
            SetWindowPos(
                self.hwnd,
                Some(owner),
                owner_rect.left - spread,
                owner_rect.top - spread,
                owner_rect.right - owner_rect.left + spread * 2,
                owner_rect.bottom - owner_rect.top + spread * 2,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER,
            )
        }
    }

    pub fn set_opacity(&self, amount: f32) {
        let _ = self.sprite.SetOpacity(amount);
    }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None::<&Visual>);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

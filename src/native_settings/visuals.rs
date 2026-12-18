//! The Settings window's Direct2D surfaces and typography.
use super::*;
use crate::indexer::IconPixels;
use crate::theme::Palette;
use controls::{HEADER, INSET, PLUGIN_ICON_SIZE, PluginImage, PluginTile, SIDEBAR, rect};
use std::{
    cell::RefCell,
    sync::{Arc, Weak},
};
use windows::{
    Win32::Graphics::{Direct2D::*, DirectWrite::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM},
    core::Interface,
};
use windows_numerics::Vector2;

pub(super) struct Scene<'a> {
    pub size: (f32, f32),
    pub dark: bool,
    pub highlight: Option<u32>,
    pub page: usize,
    pub welcome: Option<usize>,
    pub footer: &'a str,
    pub rows: &'a [Control],
    pub plugin_icons: &'a BTreeMap<[u8; 32], Arc<IconPixels>>,
    pub scroll: f32,
    pub extent: f32,
    pub editor: &'a Editor,
    pub filter: &'a Editor,
    pub store_query: &'a Editor,
    pub focus: Option<usize>,
    pub focus_visible: bool,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    pub tooltip: Option<(&'static str, D2D_RECT_F)>,
}

#[derive(Default)]
pub(super) struct Resources {
    formats: Option<Formats>,
    target: Option<Target>,
}

struct Target {
    rt: ID2D1HwndRenderTarget,
    paper: [ID2D1RadialGradientBrush; 2],
    noise: ID2D1BitmapBrush,
    metal: ID2D1LinearGradientBrush,
    ink: ID2D1SolidColorBrush,
    match_ink: ID2D1SolidColorBrush,
    plugin_bitmaps: RefCell<BTreeMap<usize, PluginBitmap>>,
}

// A weak reference keeps the allocation address reserved while its bitmap is cached.
type PluginBitmap = (Weak<IconPixels>, ID2D1Bitmap);

struct Formats {
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    prompt: IDWriteTextFormat,
    center: IDWriteTextFormat,
    plugin_letter: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    number: IDWriteTextFormat,
    title: IDWriteTextFormat,
    brand: IDWriteTextFormat,
}

impl Formats {
    fn new(dw: &IDWriteFactory) -> Result<Self> {
        let fonts = crate::render::Fonts::installed(dw);
        unsafe {
            let text = |size, weight| crate::render::text_format(dw, fonts.text, size, weight);
            let body = text(14.5, DWRITE_FONT_WEIGHT_MEDIUM)?;
            let small = text(12.5, DWRITE_FONT_WEIGHT_NORMAL)?;
            let hint = text(12.5, DWRITE_FONT_WEIGHT_NORMAL)?;
            hint.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            hint.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            let prompt = text(14.5, DWRITE_FONT_WEIGHT_MEDIUM)?;
            prompt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            let center = text(12.5, DWRITE_FONT_WEIGHT_MEDIUM)?;
            center.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let plugin_letter = text(13., DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
            plugin_letter.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let icon = crate::render::text_format(dw, fonts.icons, 14., DWRITE_FONT_WEIGHT_NORMAL)?;
            icon.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let number = text(12.5, DWRITE_FONT_WEIGHT_NORMAL)?;
            number.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            let display = |size| crate::render::text_format(dw, fonts.display, size, DWRITE_FONT_WEIGHT_BLACK);
            Ok(Self {
                body,
                small,
                hint,
                prompt,
                center,
                plugin_letter,
                icon,
                number,
                title: display(58.)?,
                brand: display(24.)?,
            })
        }
    }
}

fn color(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.,
        g: ((rgb >> 8) & 255) as f32 / 255.,
        b: (rgb & 255) as f32 / 255.,
        a,
    }
}

fn point(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn round(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    }
}

impl Target {
    fn new(rt: &ID2D1HwndRenderTarget) -> Result<Self> {
        let gradient = |stops: &[(f32, u32)]| {
            let stops: Vec<_> = stops
                .iter()
                .map(|&(position, rgb)| D2D1_GRADIENT_STOP {
                    position,
                    color: color(rgb, 1.),
                })
                .collect();
            unsafe { rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) }
        };
        let paper = |colors: [u32; 3]| {
            let stops = gradient(&[(0., colors[0]), (0.55, colors[1]), (1., colors[2])])?;
            let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                radiusX: 1.,
                radiusY: 1.,
                ..Default::default()
            };
            unsafe { rt.CreateRadialGradientBrush(&props, None, &stops) }
        };
        let light_paper = paper([0xF7F6F3, 0xEFEEEA, 0xE6E5E0])?;
        let dark_paper = paper([0x1D1D1B, 0x151514, 0x101010])?;
        let metal = gradient(&[(0., 0xFAFAFA), (1., 0xCFCFCC)])?;
        unsafe {
            Ok(Self {
                rt: rt.clone(),
                paper: [light_paper, dark_paper],
                noise: Self::noise(rt)?,
                metal: rt.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default(), None, &metal)?,
                ink: rt.CreateSolidColorBrush(&color(0, 1.), None)?,
                match_ink: rt.CreateSolidColorBrush(&color(0, 1.), None)?,
                plugin_bitmaps: RefCell::default(),
            })
        }
    }

    fn noise(rt: &ID2D1HwndRenderTarget) -> Result<ID2D1BitmapBrush> {
        const SIZE: u32 = 128;
        let mut pixels = vec![0_u32; (SIZE * SIZE) as usize];
        let mut seed = 0x9E3779B9_u32;
        for pixel in &mut pixels {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            // Black grain at up to 7% alpha, drawn at 38% opacity.
            *pixel = ((seed & 255) * 18 / 255) << 24;
        }
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
        };
        unsafe {
            let bitmap = rt.CreateBitmap(
                D2D_SIZE_U {
                    width: SIZE,
                    height: SIZE,
                },
                Some(pixels.as_ptr().cast()),
                SIZE * 4,
                &properties,
            )?;
            let brush = rt.CreateBitmapBrush(
                &bitmap,
                Some(&D2D1_BITMAP_BRUSH_PROPERTIES {
                    extendModeX: D2D1_EXTEND_MODE_WRAP,
                    extendModeY: D2D1_EXTEND_MODE_WRAP,
                    interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                }),
                None,
            )?;
            brush.SetOpacity(0.38);
            Ok(brush)
        }
    }
}

impl Resources {
    pub(super) fn layout_official_badges(&mut self, dw: &IDWriteFactory, rows: &mut [Control]) -> Result<()> {
        let mut official = rows.iter_mut().filter(|c| c.official).peekable();
        if official.peek().is_none() {
            return Ok(());
        }
        if self.formats.is_none() {
            self.formats = Some(Formats::new(dw)?);
        }
        let body = &self.formats.as_ref().unwrap().body;
        for c in official {
            let r = c.rect;
            let left = c.label_left(r);
            let available = (r.right - c.trailing - 12. - left - 17.).max(1.);
            let width = text_width(dw, body, &c.label, available, 20.)?;
            let x = left + width.min(available) + 6.;
            let y = controls::label_top(c, r) + 4.5;
            c.badge_rect = Some(rect(x, y, x + 11., y + 11.));
        }
        Ok(())
    }

    pub(super) fn draw(&mut self, rt: &ID2D1HwndRenderTarget, dw: &IDWriteFactory, scene: &Scene<'_>) -> Result<()> {
        if self.formats.is_none() {
            self.formats = Some(Formats::new(dw)?);
        }
        if self.target.as_ref().is_none_or(|target| target.rt != *rt) {
            self.target = Some(Target::new(rt)?);
        }
        let (Some(fm), Some(target)) = (&self.formats, &self.target) else {
            return Ok(());
        };
        Canvas {
            dw,
            fm,
            target,
            palette: Palette::settings(scene.dark, scene.highlight),
            query: scene.filter.text().trim(),
            dark: scene.dark,
        }
        .draw(scene)
    }
}

fn text_width(dw: &IDWriteFactory, format: &IDWriteTextFormat, text: &str, width: f32, height: f32) -> Result<f32> {
    let units: Vec<_> = text.encode_utf16().collect();
    unsafe {
        let layout = dw.CreateTextLayout(&units, format, width.max(1.), height)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        Ok(metrics.width)
    }
}

struct Canvas<'a> {
    dw: &'a IDWriteFactory,
    fm: &'a Formats,
    target: &'a Target,
    palette: Palette,
    query: &'a str,
    dark: bool,
}

impl Canvas<'_> {
    fn fill(&self, r: D2D_RECT_F, radius: f32, color: &D2D1_COLOR_F) {
        unsafe {
            self.target.ink.SetColor(color);
            self.target.rt.FillRoundedRectangle(&round(r, radius), &self.target.ink);
        }
    }

    fn outline(&self, r: D2D_RECT_F, radius: f32, width: f32, color: &D2D1_COLOR_F) {
        unsafe {
            self.target.ink.SetColor(color);
            self.target
                .rt
                .DrawRoundedRectangle(&round(r, radius), &self.target.ink, width, None);
        }
    }

    fn line(&self, from: Vector2, to: Vector2, stroke: f32, color: &D2D1_COLOR_F) {
        unsafe {
            self.target.ink.SetColor(color);
            self.target.rt.DrawLine(from, to, &self.target.ink, stroke, None);
        }
    }

    fn disc(&self, x: f32, y: f32, radius: f32, color: &D2D1_COLOR_F) {
        unsafe {
            self.target.ink.SetColor(color);
            self.target.rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: point(x, y),
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.target.ink,
            );
        }
    }

    fn chip(&self, r: D2D_RECT_F, radius: f32) {
        self.chip_state(r, radius, false);
    }

    fn chip_state(&self, r: D2D_RECT_F, radius: f32, active: bool) {
        let shadow = if self.dark { 0x000000 } else { 0x31291E };
        self.fill(
            rect(r.left + 1., r.top + 2., r.right - 1., r.bottom + 2.5),
            radius,
            &color(shadow, 0.12),
        );
        self.fill(
            rect(r.left, r.top + 1., r.right, r.bottom + 1.),
            radius,
            &color(shadow, 0.15),
        );
        self.fill(r, radius, &self.palette.tile);
        if active {
            self.fill(r, radius, &self.palette.divider);
        }
        self.outline(r, radius, 1., &self.palette.divider);
    }

    fn text(&self, value: &str, r: D2D_RECT_F, format: &IDWriteTextFormat, fg: &D2D1_COLOR_F) {
        self.draw_text(value, r, format, fg, None, 0.);
    }

    fn row_text(&self, value: &str, r: D2D_RECT_F, format: &IDWriteTextFormat, fg: &D2D1_COLOR_F) {
        self.draw_text(value, r, format, fg, controls::matched(value, self.query), 0.);
    }

    fn draw_text(
        &self,
        value: &str,
        r: D2D_RECT_F,
        format: &IDWriteTextFormat,
        fg: &D2D1_COLOR_F,
        matched: Option<std::ops::Range<usize>>,
        spacing: f32,
    ) {
        if value.is_empty() || r.left >= r.right || r.top >= r.bottom {
            return;
        }
        let units: Vec<_> = value.encode_utf16().collect();
        let t = self.target;
        unsafe {
            t.ink.SetColor(fg);
            if (matched.is_some() || spacing != 0. || format == &self.fm.number)
                && let Ok(layout) = self
                    .dw
                    .CreateTextLayout(&units, format, r.right - r.left, r.bottom - r.top)
            {
                let all = DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: units.len() as u32,
                };
                if spacing != 0.
                    && let Ok(layout) = layout.cast::<IDWriteTextLayout1>()
                {
                    let _ = layout.SetCharacterSpacing(0., spacing, 0., all);
                }
                if format == &self.fm.number
                    && let Ok(typography) = self.dw.CreateTypography()
                {
                    let _ = typography.AddFontFeature(DWRITE_FONT_FEATURE {
                        nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                        parameter: 1,
                    });
                    let _ = layout.SetTypography(&typography, all);
                }
                if let Some(range) = matched {
                    t.match_ink.SetColor(&self.palette.match_text);
                    let _ = layout.SetDrawingEffect(
                        &t.match_ink,
                        DWRITE_TEXT_RANGE {
                            startPosition: value[..range.start].encode_utf16().count() as u32,
                            length: value[range].encode_utf16().count() as u32,
                        },
                    );
                }
                t.rt.DrawTextLayout(point(r.left, r.top), &layout, &t.ink, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            } else {
                t.rt.DrawText(
                    &units,
                    format,
                    &r,
                    &t.ink,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
    }

    fn draw(&self, scene: &Scene<'_>) -> Result<()> {
        let t = self.target;
        let p = &self.palette;
        let (width, height) = scene.size;
        let welcome = scene.welcome.is_some();
        let main = if welcome { INSET } else { SIDEBAR + INSET };
        let bounds = rect(0., 0., width, height);
        let paper = &t.paper[usize::from(self.dark)];
        unsafe {
            t.rt.Clear(Some(&p.background));
            paper.SetCenter(point(width * 0.28, height * 0.18));
            paper.SetRadiusX((width * 1.2).max(1.));
            paper.SetRadiusY((height * 0.9).max(1.));
            t.rt.FillRectangle(&bounds, paper);
        }
        let (_, title) = PAGES
            .iter()
            .find(|&&(id, _)| id == scene.page)
            .copied()
            .unwrap_or(PAGES[0]);
        let heading = match scene.welcome {
            Some(0) => "welcome.".into(),
            Some(1) => "shortcut.".into(),
            Some(_) => "startup.".into(),
            None if !self.query.is_empty() => "find.".into(),
            None => format!("{title}."),
        };
        self.draw_text(
            &heading,
            rect(main, 30., width - INSET, 118.),
            &self.fm.title,
            &p.text,
            None,
            -2.9,
        );

        if let Some(step) = scene.welcome {
            for i in 0..3 {
                let x = width - INSET - 74. + i as f32 * 26.;
                self.fill(
                    rect(x, 66., x + 22., 68.),
                    1.,
                    if i <= step { &p.text } else { &p.divider },
                );
            }
        } else {
            self.draw_text("wisp.", rect(24., 26., 160., 60.), &self.fm.brand, &p.text, None, -1.08);
            self.line(point(SIDEBAR - 0.5, 0.), point(SIDEBAR - 0.5, height), 1., &p.divider);
            self.text(
                scene.footer,
                rect(24., height - 52., 160., height - 18.),
                &self.fm.hint,
                &p.placeholder,
            );
            for (i, c) in scene.rows[..SIDEBAR_COUNT].iter().enumerate() {
                if i == 0 {
                    self.text_box(
                        c,
                        c.rect,
                        scene.filter.text(),
                        (scene.focus == Some(i)).then_some(scene.filter),
                        true,
                    )?;
                    continue;
                }
                let r = c.rect;
                let active = self.query.is_empty() && PAGES[i - 1].0 == scene.page;
                let fg = if active { &p.text } else { &p.placeholder };
                if scene.hover == Some(i) || scene.pressed == Some(i) {
                    self.fill(r, 5., &p.divider);
                }
                if scene.focus == Some(i) && scene.focus_visible {
                    self.outline(r, 5., 1.5, &p.accent);
                }
                let y = (r.top + r.bottom) / 2.;
                self.line(
                    point(r.left, y),
                    point(r.left + if active { 16. } else { 10. }, y),
                    1.5,
                    fg,
                );
                self.text(
                    &c.label,
                    rect(r.left + 26., r.top, r.right, r.bottom),
                    &self.fm.body,
                    fg,
                );
            }
        }

        unsafe {
            t.rt.PushAxisAlignedClip(
                &rect(main - 2., HEADER, width, height),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
        let result = self.rows(scene);
        unsafe {
            t.rt.PopAxisAlignedClip();
        }
        result?;
        if scene.extent > height {
            let area = height - HEADER;
            let total = scene.extent - HEADER;
            let thumb = area * area / total;
            let y = HEADER + scene.scroll / total * area;
            self.fill(rect(width - 7., y + 2., width - 4., y + thumb - 2.), 1.5, &p.scrollbar);
        }
        unsafe { t.rt.FillRectangle(&bounds, &t.noise) };
        if let Some((text, anchor)) = scene.tooltip {
            self.tooltip(text, anchor, width, height)?;
        }
        Ok(())
    }

    fn tooltip(&self, text: &str, anchor: D2D_RECT_F, width: f32, height: f32) -> Result<()> {
        let available = (width - 16.).max(1.);
        let bubble_width = (text_width(self.dw, &self.fm.small, text, available, 26.)? + 18.).min(available);
        let x = ((anchor.left + anchor.right - bubble_width) / 2.).clamp(8., 8. + available - bubble_width);
        let y = if anchor.top >= 40. {
            anchor.top - 32.
        } else {
            (anchor.bottom + 6.).clamp(8., (height - 34.).max(8.))
        };
        let r = rect(x, y, x + bubble_width, y + 26.);
        let p = &self.palette;
        self.fill(rect(r.left, r.top + 2., r.right, r.bottom + 2.), 7., &color(0, 0.14));
        self.fill(r, 7., &p.tile);
        self.outline(r, 7., 1., &p.divider);
        self.text(
            text,
            rect(r.left + 9., r.top, r.right - 8., r.bottom),
            &self.fm.small,
            &p.text,
        );
        Ok(())
    }

    fn rows(&self, scene: &Scene<'_>) -> Result<()> {
        let p = &self.palette;
        let mut previous = false;
        let mut in_channel_row = false;
        let rows = &scene.rows[SIDEBAR_COUNT..];
        if rows.iter().all(|c| matches!(c.id.as_str(), "error" | "config-help")) && !self.query.is_empty() {
            let x = SIDEBAR + INSET;
            self.text(
                "No matching settings.",
                rect(x, HEADER + 12., scene.size.0 - INSET, HEADER + 44.),
                &self.fm.body,
                &p.subtext,
            );
        }
        for (offset, c) in rows.iter().enumerate() {
            let i = offset + SIDEBAR_COUNT;
            let mut r = c.rect;
            r.top -= scene.scroll;
            r.bottom -= scene.scroll;
            if controls::section(c) {
                self.row_text(
                    &c.label,
                    rect(r.left, r.top + 4., r.right, r.top + 24.),
                    &self.fm.small,
                    &p.placeholder,
                );
                previous = false;
                continue;
            }
            let inline = controls::inline(&c.id) || matches!(c.kind, Kind::PluginButton { .. });
            let channel = controls::is_channel(&c.id);
            if r.bottom >= HEADER && r.top < scene.size.1 {
                if previous && !inline && (!channel || !in_channel_row) {
                    self.line(point(r.left, r.top + 0.5), point(r.right, r.top + 0.5), 1., &p.divider);
                }
                let focus = scene.focus == Some(i);
                let is_text = matches!(c.kind, Kind::Text(_));
                let mut badge = c.badge_rect;
                if let Some(r) = &mut badge {
                    r.top -= scene.scroll;
                    r.bottom -= scene.scroll;
                }
                let surface = if let Some(badge) = badge.filter(|_| matches!(c.kind, Kind::PluginListing { .. })) {
                    rect(badge.left - 3., badge.top - 3., badge.right + 3., badge.bottom + 3.)
                } else if matches!(c.kind, Kind::PluginButton { .. }) {
                    r
                } else {
                    rect(r.left - 5., r.top + 3., r.right + 3., r.bottom - 3.)
                };
                let active = c.focusable() && (scene.hover == Some(i) || scene.pressed == Some(i));
                let plugin_button = matches!(c.kind, Kind::PluginButton { .. });
                if active && !is_text && !plugin_button {
                    self.fill(surface, 6., &p.divider);
                }
                let editor = if c.id == controls::STORE_SEARCH {
                    scene.store_query
                } else {
                    scene.editor
                };
                if let Some(tile) = &c.plugin_tile {
                    let pixels = match &tile.image {
                        Some(PluginImage::Installed(pixels)) => Some(pixels),
                        Some(PluginImage::Store(source)) => scene.plugin_icons.get(&source.sha256),
                        None => None,
                    };
                    self.plugin_icon(c, r, tile, pixels);
                }
                self.row(c, r, badge, focus.then_some(editor), active)?;
                if let Some(badge) = badge {
                    self.official_badge(badge);
                }
                if focus && scene.focus_visible && !is_text {
                    self.outline(surface, if plugin_button { 7. } else { 6. }, 1.5, &p.accent);
                }
            }
            if !inline {
                previous = true;
            }
            in_channel_row = channel;
        }
        Ok(())
    }

    fn plugin_icon(&self, c: &Control, row: D2D_RECT_F, tile: &PluginTile, pixels: Option<&Arc<IconPixels>>) {
        let (mut dpi_x, mut dpi_y) = (96., 96.);
        let rt = &self.target.rt;
        unsafe { rt.GetDpi(&mut dpi_x, &mut dpi_y) };
        let snap = |dip: f32, dpi: f32| (dip * dpi / 96.).round() * 96. / dpi;
        let x = snap(row.left, dpi_x);
        let two_lines = !c.hint.is_empty() || matches!(c.kind, Kind::PluginListing { .. });
        let y = snap(controls::label_top(c, row) + if two_lines { 8. } else { -2. }, dpi_y);
        let r = rect(x, y, x + PLUGIN_ICON_SIZE, y + PLUGIN_ICON_SIZE);
        if let Some(pixels) = pixels {
            let key = Arc::as_ptr(pixels) as usize;
            let mut bitmaps = self.target.plugin_bitmaps.borrow_mut();
            if !bitmaps.contains_key(&key) {
                if bitmaps.len() >= 128 {
                    bitmaps.clear();
                }
                if let Some(bitmap) = crate::render::bitmap_from_pixels(rt, pixels) {
                    bitmaps.insert(key, (Arc::downgrade(pixels), bitmap));
                }
            }
            if let Some((_, bitmap)) = bitmaps.get(&key) {
                unsafe { rt.DrawBitmap(bitmap, Some(&r), 1., D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
                return;
            }
        }
        self.fill(r, 6., &color(tile.color, 1.));
        self.text(&tile.letter, r, &self.fm.plugin_letter, &color(0xFFFFFF, 1.));
    }

    fn official_badge(&self, badge: D2D_RECT_F) {
        let x = badge.left + 5.5;
        let y = badge.top + 5.5;
        let accent = self.palette.accent;
        // Keep the white check distinct on light accent colors.
        let scale = 0.58 / accent.r.max(accent.g).max(accent.b).max(0.58);
        self.disc(
            x,
            y,
            5.5,
            &D2D1_COLOR_F {
                r: accent.r * scale,
                g: accent.g * scale,
                b: accent.b * scale,
                ..accent
            },
        );
        let white = color(0xFFFFFF, 1.);
        self.line(point(x - 2.5, y), point(x - 0.7, y + 1.8), 1.15, &white);
        self.line(point(x - 0.7, y + 1.8), point(x + 2.6, y - 1.8), 1.15, &white);
    }

    fn row(
        &self,
        c: &Control,
        r: D2D_RECT_F,
        official: Option<D2D_RECT_F>,
        editor: Option<&Editor>,
        active: bool,
    ) -> Result<()> {
        let p = &self.palette;
        let fg = if c.enabled { &p.text } else { &p.placeholder };
        let mid = (r.top + r.bottom) / 2.;
        let mut content_left = r.right + 12. - c.trailing;
        let mut label_top = controls::label_top(c, r);
        let label_left = c.label_left(r);
        let name_right = |right: f32| official.map_or(right, |b| right.min(b.left - 5.));

        match &c.kind {
            Kind::PluginListing {
                author,
                unofficial,
                status,
                badge,
                badge_offset,
            } => {
                // The same name and description lines as every other row.
                let label_right = r.right - c.trailing - 12.;
                let top = label_top;
                self.row_text(
                    &c.label,
                    rect(label_left, top, name_right(label_right), top + 20.),
                    &self.fm.body,
                    fg,
                );
                self.row_text(
                    &c.hint,
                    rect(label_left, top + 20., label_right, top + 40.),
                    &self.fm.small,
                    &p.subtext,
                );
                let mut y = top + 44.;
                if *unofficial {
                    let tag = rect(label_left, y, label_left + 64., y + 19.);
                    self.fill(tag, 5., &p.divider);
                    self.text("Unofficial", tag, &self.fm.center, &p.subtext);
                    self.row_text(
                        author,
                        rect(tag.right + 8., y, label_right, y + 19.),
                        &self.fm.small,
                        &p.subtext,
                    );
                    y += 24.;
                }
                if !status.is_empty() {
                    self.row_text(
                        status,
                        rect(label_left, y, label_right, r.bottom - 4.),
                        &self.fm.hint,
                        &p.subtext,
                    );
                }
                if !badge.is_empty() {
                    let right = r.right - badge_offset;
                    let mid = (r.top + r.bottom) / 2.;
                    self.text(
                        badge,
                        rect(right - 110., mid - 10., right, mid + 10.),
                        &self.fm.number,
                        &p.subtext,
                    );
                }
                return Ok(());
            }
            Kind::PluginPrompt => {
                self.row_text(
                    &c.label,
                    rect(r.left, r.top + 6., r.right - 164., r.bottom - 6.),
                    &self.fm.prompt,
                    fg,
                );
                return Ok(());
            }
            Kind::PluginButton {
                label,
                icon,
                destructive,
                ..
            } => {
                self.chip_state(r, 7., active);
                let red = color(if self.dark { 0xF4A4A2 } else { 0x9E2A2A }, 1.);
                if let Some(icon) = icon {
                    self.text(
                        icon,
                        r,
                        &self.fm.icon,
                        if c.selected && c.enabled { &p.accent } else { fg },
                    );
                } else {
                    self.text(label, r, &self.fm.center, if *destructive { &red } else { fg });
                }
                return Ok(());
            }
            Kind::Heading if c.hint.is_empty() => {
                self.row_text(
                    &c.label,
                    rect(r.left, r.top + 8., r.right, r.bottom),
                    &self.fm.hint,
                    if c.id == "error" { &p.match_text } else { &p.subtext },
                );
                return Ok(());
            }
            Kind::Heading => {}
            Kind::Link(s) | Kind::Button(s) => {
                let button = if controls::inline(&c.id) || matches!(c.id.as_str(), "next" | "back") {
                    r
                } else {
                    controls::right_field(
                        &r,
                        (s.chars().count() as f32 * 7. + if c.id == "picker" { 34. } else { 23. }).clamp(54., 172.),
                        28.,
                    )
                };
                content_left = button.left;
                self.chip(button, 7.);
                if c.id == "picker"
                    && let Some(tint) = crate::theme::Tint::parse(s)
                {
                    self.disc(button.left + 13., mid, 6., &color(tint.rgb, 1.));
                    self.text(
                        s,
                        rect(button.left + 23., button.top, button.right - 4., button.bottom),
                        &self.fm.center,
                        fg,
                    );
                } else if c.label.is_empty() {
                    self.row_text(s, button, &self.fm.center, fg);
                } else {
                    self.text(s, button, &self.fm.center, fg);
                }
            }
            Kind::Toggle(on) => {
                let track = controls::right_field(&r, 34., 20.);
                content_left = content_left.min(track.left);
                let accent = if c.enabled { &p.accent } else { fg };
                let fill = if *on { accent } else { &p.divider };
                self.fill(track, 10., fill);
                let x = if *on { track.right - 10. } else { track.left + 10. };
                self.disc(x, mid + 1., 8.3, &color(0, 0.23));
                let knob = if self.dark && *on {
                    &p.background
                } else if self.dark {
                    &p.subtext
                } else {
                    &color(0xFFFFFF, 1.)
                };
                self.disc(x, mid, 8., knob);
            }
            Kind::Select { choices, selected } => {
                let field = controls::choice_field(c, &r, choices);
                content_left = field.left;
                self.choices(c, field, choices, *selected, fg);
            }
            Kind::Slider { value, min, max } => {
                let track = controls::slider_track(&r);
                content_left = track.left - 8.;
                self.slider(c, track, *value, *min..=*max);
            }
            Kind::Text(value) => {
                let field = controls::text_field(c, &r);
                if matches!(c.id.as_str(), "search_url" | "folder") || controls::is_channel(&c.id) {
                    label_top = r.top + 4.;
                } else {
                    content_left = field.left;
                }
                self.text_box(c, field, value, editor, false)?;
            }
            Kind::Color(value) => {
                let field = controls::text_field(c, &r);
                content_left = field.left;
                self.text_box(c, field, value, editor, false)?;
                // The last saved colour stays while invalid text is edited.
                if let Some(tint) = crate::theme::Tint::parse(value) {
                    self.disc(field.right - 12., mid, 6., &color(tint.rgb, 1.));
                }
            }
        }
        let label_right = content_left - 12.;
        self.row_text(
            &c.label,
            rect(label_left, label_top, name_right(label_right), label_top + 20.),
            &self.fm.body,
            fg,
        );
        if !c.hint.is_empty() {
            let hint = rect(label_left, label_top + 20., label_right, r.bottom - 2.);
            self.row_text(&c.hint, hint, &self.fm.hint, &p.subtext);
        }
        Ok(())
    }

    fn choices(
        &self,
        c: &Control,
        field: D2D_RECT_F,
        choices: &[(String, String)],
        selected: usize,
        fg: &D2D1_COLOR_F,
    ) {
        let p = &self.palette;
        let mid = (field.top + field.bottom) / 2.;
        if controls::swatches(&c.id) {
            for (i, (value, _)) in choices.iter().enumerate() {
                let x = field.left + 12. + i as f32 * 24.;
                let fill = crate::theme::Tint::parse(value).map_or_else(
                    || Palette::settings_system_accent(self.dark),
                    |tint| color(tint.rgb, 1.),
                );
                let fill = D2D1_COLOR_F {
                    a: if c.enabled { 1. } else { 0.4 },
                    ..fill
                };
                if i == selected {
                    let rt = &self.target.rt;
                    unsafe {
                        self.target.ink.SetColor(fg);
                        rt.DrawEllipse(
                            &D2D1_ELLIPSE {
                                point: point(x, mid),
                                radiusX: 11.,
                                radiusY: 11.,
                            },
                            &self.target.ink,
                            1.5,
                            None,
                        );
                    }
                }
                self.disc(x, mid + 1.5, 9., &color(0, 0.18));
                self.disc(x, mid, 9., &fill);
            }
        } else if controls::segmented(&c.id) {
            self.fill(field, 8., &p.divider);
            let mut left = field.left + 2.;
            for (i, (_, name)) in choices.iter().enumerate() {
                let width = controls::segment_width(name);
                let cell = rect(left + 1., field.top + 2., left + width - 1., field.bottom - 2.);
                if i == selected {
                    self.chip(cell, 6.);
                }
                self.text(name, cell, &self.fm.center, if i == selected { fg } else { &p.subtext });
                left += width;
            }
        } else if let Some((_, name)) = choices.get(selected) {
            self.chip(field, 7.);
            self.text(
                name,
                rect(field.left + 8., field.top, field.right - 19., field.bottom),
                &self.fm.small,
                fg,
            );
            let x = field.right - 10.;
            self.line(point(x - 3., mid - 1.), point(x, mid + 2.), 1., &p.subtext);
            self.line(point(x, mid + 2.), point(x + 3., mid - 1.), 1., &p.subtext);
        }
    }

    fn slider(&self, c: &Control, track: D2D_RECT_F, value: i64, range: std::ops::RangeInclusive<i64>) {
        let p = &self.palette;
        let y = (track.top + track.bottom) / 2.;
        let x = track.left
            + (track.right - track.left) * (value - range.start()) as f32 / (range.end() - range.start()) as f32;
        let mut tick = p.placeholder;
        tick.a = 0.5;
        let tick_count = ((track.right - track.left) / 15.).round().max(1.) as usize;
        for n in 0..=tick_count {
            let at = track.left + (track.right - track.left) * n as f32 / tick_count as f32;
            self.line(point(at, y + 7.), point(at, y + 11.), 1., &tick);
        }
        self.line(point(track.left, y), point(track.right, y), 2., &p.divider);
        let fill = if c.enabled { &p.accent } else { &p.placeholder };
        self.line(point(track.left, y), point(x, y), 2., fill);
        self.disc(x, y + 1.5, 8.5, &color(0, 0.32));
        unsafe {
            self.target.metal.SetStartPoint(point(x - 6., y - 6.));
            self.target.metal.SetEndPoint(point(x + 6., y + 7.));
            self.target.rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: point(x, y),
                    radiusX: 8.,
                    radiusY: 8.,
                },
                &self.target.metal,
            );
        }
        let value = if c.id == "dock_icon_size" {
            format!("{value} DIP")
        } else if c.unit.is_empty() {
            value.to_string()
        } else {
            format!("{value} {}", c.unit)
        };
        self.text(
            &value,
            rect(track.right + 10., track.top, c.rect.right, track.bottom),
            &self.fm.number,
            &p.subtext,
        );
    }

    fn text_box(&self, c: &Control, r: D2D_RECT_F, value: &str, editor: Option<&Editor>, find: bool) -> Result<()> {
        let p = &self.palette;
        self.chip(r, 8.);
        if editor.is_some() {
            self.outline(r, 8., 1.5, &p.accent);
        }
        let empty = value.is_empty() && editor.is_none_or(|editor| editor.text().is_empty());
        let store_search = c.id == controls::STORE_SEARCH;
        let (left, right) = if find || store_search {
            let x = r.left + 12.;
            let y = (r.top + r.bottom) / 2. - 1.;
            self.outline(rect(x - 3.5, y - 3.5, x + 3.5, y + 3.5), 4., 1., &p.placeholder);
            self.line(point(x + 2., y + 2.), point(x + 6., y + 6.), 1., &p.placeholder);
            if find && empty && editor.is_none() {
                let hint = rect(r.right - 18., r.top + 7., r.right - 5., r.bottom - 7.);
                self.outline(hint, 4., 1., &p.divider);
                self.text("/", hint, &self.fm.center, &p.placeholder);
            }
            (
                r.left + 23.,
                r.right - if find && empty && editor.is_none() { 20. } else { 8. },
            )
        } else {
            (r.left + 9., r.right - 9.)
        };
        let value = editor.map_or(value, Editor::text);
        let placeholder = if find {
            "find a setting"
        } else if store_search {
            "Search plugins"
        } else if c.id == "folder" {
            "Folder name"
        } else {
            ""
        };
        let bounds = rect(left, r.top, right, r.bottom);
        let fg = if c.enabled { &p.text } else { &p.placeholder };
        if let Some(editor) = editor {
            if store_search && empty {
                self.text(placeholder, bounds, &self.fm.small, &p.subtext);
            }
            self.edit(bounds, value, editor, fg)?;
        } else {
            self.text(
                if empty { placeholder } else { value },
                bounds,
                &self.fm.small,
                if empty && store_search {
                    &p.subtext
                } else if empty {
                    &p.placeholder
                } else {
                    fg
                },
            );
        }
        Ok(())
    }

    fn edit(&self, r: D2D_RECT_F, value: &str, editor: &Editor, fg: &D2D1_COLOR_F) -> Result<()> {
        let p = &self.palette;
        let units: Vec<_> = value.encode_utf16().collect();
        let height = r.bottom - r.top;
        unsafe {
            let layout = self
                .dw
                .CreateTextLayout(&units, &self.fm.small, (r.right - r.left).max(1.), height)?;
            let position = |byte: usize| {
                let mut x = 0.;
                let mut y = 0.;
                let mut metrics = DWRITE_HIT_TEST_METRICS::default();
                let _ = layout.HitTestTextPosition(
                    value[..byte].encode_utf16().count() as u32,
                    false,
                    &mut x,
                    &mut y,
                    &mut metrics,
                );
                x
            };
            let caret = position(editor.caret());
            let left = r.left - (caret - (r.right - r.left) + 1.).max(0.);
            let rt = &self.target.rt;
            rt.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let selection = editor.selection();
            if !selection.is_empty() {
                self.fill(
                    rect(
                        left + position(selection.start),
                        r.top + 5.,
                        left + position(selection.end),
                        r.bottom - 5.,
                    ),
                    2.,
                    &p.text_selection,
                );
            }
            self.target.ink.SetColor(fg);
            rt.DrawTextLayout(
                point(left, r.top),
                &layout,
                &self.target.ink,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            self.line(
                point(left + caret, r.top + 6.),
                point(left + caret, r.bottom - 6.),
                1.5,
                &p.accent,
            );
            rt.PopAxisAlignedClip();
        }
        Ok(())
    }
}

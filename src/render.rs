//! Draws with Direct2D and DirectWrite in device-independent pixels (DIPs).
//! The render target's DPI controls scaling.

#[path = "render/quick.rs"]
mod quick;

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{Interface, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

/// Draws an icon bitmap with high-quality cubic filtering, so a large source
/// scaled down to a small icon stays sharp instead of aliasing. Falls back to
/// linear filtering where the target has no device context.
pub(crate) fn draw_icon(rt: &ID2D1RenderTarget, bitmap: &ID2D1Bitmap, area: &D2D_RECT_F, opacity: f32) {
    unsafe {
        match rt.cast::<ID2D1DeviceContext>() {
            Ok(context) => context.DrawBitmap(
                bitmap,
                Some(area),
                opacity,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            ),
            Err(_) => rt.DrawBitmap(bitmap, Some(area), opacity, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None),
        }
    }
}

use crate::dock::logic::Edge;
use crate::indexer::IconPixels;
use crate::search::{Kind, ResultItem};
use crate::surface::nav::{self, Rect};
use crate::surface::{Input, Widget};
use crate::theme::Palette;
use crate::util::{wide, with_utf16};

pub mod layout {
    pub const WIDTH: f32 = 680.0;
    pub const INPUT_H: f32 = 58.0;
    pub const ROW_H: f32 = 52.0;
    pub const PAD: f32 = 8.0;
    pub const LIST_PAD: f32 = 6.0;
    pub const LIST_TOP: f32 = INPUT_H + 1.0 + LIST_PAD;
    /// A section's title above its results, such as "Apps".
    pub const HEADER_H: f32 = 28.0;

    pub fn height(rows: usize) -> f32 {
        if rows == 0 {
            INPUT_H
        } else {
            LIST_TOP + rows as f32 * ROW_H + LIST_PAD
        }
    }

    /// Where the query box starts in a window `window_h` DIPs tall. At the
    /// bottom of the screen the box is the window's last row.
    pub fn input_top(window_h: f32, bottom: bool) -> f32 {
        if bottom { window_h - INPUT_H } else { 0.0 }
    }

    // `sections` holds the section of each visible row, or 0 where results
    // have no sections. A header sits above each run of one section, where
    // the run starts on screen: at its first row, or at its last when results
    // stack upward from a query box at the bottom.

    /// Whether visible row `row` has its section's header above it.
    pub fn header_at(sections: &[u8], row: usize, bottom: bool) -> bool {
        let section = sections[row];
        if section == 0 {
            false
        } else if bottom {
            sections.get(row + 1) != Some(&section)
        } else {
            row == 0 || sections[row - 1] != section
        }
    }

    /// The headers between the query box and visible row `row`.
    fn headers_before(sections: &[u8], row: usize, bottom: bool) -> usize {
        let rows = if bottom { 0..row } else { 0..row + 1 };
        rows.filter(|&r| header_at(sections, r, bottom)).count()
    }

    /// The height of the visible rows and their headers.
    pub fn rows_h(sections: &[u8]) -> f32 {
        let headers = (0..sections.len()).filter(|&r| header_at(sections, r, false)).count();
        sections.len() as f32 * ROW_H + headers as f32 * HEADER_H
    }

    /// How many rows, from the first of `sections`, fit with their headers
    /// in `room` DIPs. The first row always fits.
    pub fn rows_that_fit(sections: impl IntoIterator<Item = u8>, room: f32) -> usize {
        let (mut rows, mut headers, mut previous) = (0, 0, 0);
        for section in sections {
            headers += usize::from(section != 0 && section != previous);
            if rows > 0 && (rows + 1) as f32 * ROW_H + headers as f32 * HEADER_H > room {
                break;
            }
            rows += 1;
            previous = section;
        }
        rows
    }

    /// The window's height for these visible rows.
    pub fn list_height(sections: &[u8]) -> f32 {
        if sections.is_empty() {
            INPUT_H
        } else {
            LIST_TOP + rows_h(sections) + LIST_PAD
        }
    }

    /// The top of visible row `row`. At the bottom of the screen, results
    /// stack upward so the best match sits next to the query box.
    pub fn row_top(row: usize, sections: &[u8], window_h: f32, bottom: bool) -> f32 {
        let offset = row as f32 * ROW_H + headers_before(sections, row, bottom) as f32 * HEADER_H;
        if bottom {
            window_h - LIST_TOP - offset - ROW_H
        } else {
            LIST_TOP + offset
        }
    }

    /// The visible row at window DIP `y`, if one is there. Headers are no row.
    pub fn row_at(y: f32, sections: &[u8], window_h: f32, bottom: bool) -> Option<usize> {
        (0..sections.len()).find(|&row| {
            let top = row_top(row, sections, window_h, bottom);
            y >= top && y < top + ROW_H
        })
    }

    /// Where a surface's widgets start. At the bottom of the screen the
    /// surface fills the rows above the query box, even in a taller window
    /// grown from a side dock.
    pub fn surface_top(bottom: bool, window_h: f32, view_h: f32) -> f32 {
        if bottom {
            (window_h - LIST_TOP - view_h).max(LIST_PAD)
        } else {
            LIST_TOP
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn bottom_rows_stack_upward_from_the_query_box() {
            let h = height(3);
            assert_eq!(h, 227.0);
            assert_eq!(list_height(&[0; 3]), h);
            assert_eq!(input_top(h, true), 169.0);
            // The first result sits directly above the divider and padding.
            assert_eq!(row_top(0, &[0; 3], h, true), 110.0);
            assert_eq!(row_top(2, &[0; 3], h, true), 6.0);
            assert_eq!(row_top(1, &[0; 3], h, false), 117.0);
        }

        #[test]
        fn surface_and_rows_share_the_bottom_anchor_in_a_tall_window() {
            assert_eq!(surface_top(true, INPUT_H, 0.0), LIST_PAD);
            for rows in 1..=4 {
                let h = height(rows);
                let view_h = rows as f32 * ROW_H;
                assert_eq!(surface_top(true, h, view_h), LIST_PAD);
                let tall = h + 160.0;
                assert_eq!(surface_top(true, tall, view_h), LIST_PAD + 160.0);
                // The last visible result is the top of the rows area.
                assert_eq!(
                    row_top(rows - 1, &[0; 4][..rows], tall, true),
                    surface_top(true, tall, view_h)
                );
            }
        }

        #[test]
        fn row_hit_testing_matches_drawing() {
            for (bottom, centers, query_y, empty_y) in [
                (false, [91., 143., 195., 247.], 1., 222.),
                (true, [188., 136., 84., 32.], 222., 7.),
            ] {
                for (row, mid) in centers.into_iter().enumerate() {
                    assert_eq!(row_at(mid, &[0; 4], 279., bottom), Some(row));
                }
                assert_eq!(row_at(query_y, &[0; 4], 279., bottom), None);
                assert_eq!(row_at(empty_y, &[0; 2], 279., bottom), None);
            }
        }

        #[test]
        fn a_header_opens_each_section_where_it_starts_on_screen() {
            let sections = [1, 1, 3, 7];
            let h = list_height(&sections);
            assert_eq!(h, LIST_TOP + 4.0 * ROW_H + 3.0 * HEADER_H + LIST_PAD);
            // From the top: a header above rows 0, 2 and 3.
            assert_eq!(row_top(0, &sections, h, false), LIST_TOP + HEADER_H);
            assert_eq!(row_top(1, &sections, h, false), LIST_TOP + HEADER_H + ROW_H);
            assert_eq!(row_top(2, &sections, h, false), LIST_TOP + 2.0 * HEADER_H + 2.0 * ROW_H);
            // From the bottom: the best match sits on the query box, and each
            // header above the run's last row.
            assert!(header_at(&sections, 1, true) && !header_at(&sections, 0, true));
            assert_eq!(row_top(0, &sections, h, true), h - LIST_TOP - ROW_H);
            assert_eq!(row_top(2, &sections, h, true), h - LIST_TOP - 3.0 * ROW_H - HEADER_H);
            for bottom in [false, true] {
                for row in 0..4 {
                    let mid = row_top(row, &sections, h, bottom) + ROW_H / 2.0;
                    assert_eq!(row_at(mid, &sections, h, bottom), Some(row));
                }
                // The first header, above the first row, is no row.
                let header = if bottom {
                    row_top(1, &sections, h, true) - HEADER_H / 2.0
                } else {
                    LIST_TOP + HEADER_H / 2.0
                };
                assert_eq!(row_at(header, &sections, h, bottom), None);
            }
            // Without sections, there are no headers.
            assert!(!(0..3).any(|row| header_at(&[0; 3], row, false)));
        }

        #[test]
        fn rows_that_fit_leave_room_for_their_headers() {
            let lists: [&[u8]; 6] = [
                &[],
                &[0, 0, 0, 0],
                &[1, 1, 3, 7],
                &[1, 2, 3, 4, 5, 6],
                &[2, 2, 2, 0, 2, 2],
                &[7, 1, 1, 1, 1, 1, 1, 3],
            ];
            for sections in lists {
                for budget in 0..=8 {
                    let room = budget as f32 * ROW_H;
                    // The longest run of rows from the first that fits, or one row.
                    let expected = (1..=sections.len())
                        .rev()
                        .find(|&rows| rows == 1 || rows_h(&sections[..rows]) <= room)
                        .unwrap_or(0);
                    assert_eq!(
                        rows_that_fit(sections.iter().copied(), room),
                        expected,
                        "{sections:?} {budget}"
                    );
                }
            }
            // Headers use room that rows would have had.
            assert_eq!(rows_that_fit([1, 1, 3, 7], 4.0 * ROW_H), 2);
            assert_eq!(rows_that_fit([0, 0, 0, 0], 4.0 * ROW_H), 4);
        }
    }
}
use layout::*;

const ICON: f32 = 32.0;
const ICON_X: f32 = PAD + 12.0;
const TEXT_X: f32 = ICON_X + ICON + 14.0;
const HINT_W: f32 = 112.0;
const INPUT_TEXT_X: f32 = 52.0;

/// What the dock draws on the launcher's glass during a morph.
pub enum DockPart {
    /// The light on the glass, beneath the rim.
    Light,
    /// Its row of icons, and the rest.
    Row,
}

pub struct Frame<'a> {
    pub palette: &'a Palette,
    pub width: f32,
    pub text: &'a str,
    /// UTF-16 offsets into `text`.
    pub caret: u32,
    pub anchor: u32,
    pub caret_visible: bool,
    pub placeholder: &'a str,
    /// The open list's name, shown before the query, as in "Wi-Fi ›".
    pub chip: Option<&'a str>,
    /// A list or surface is open, so rows offer no Tab list of their own.
    pub scoped: bool,
    pub results: &'a [ResultItem],
    pub selected: usize,
    /// How far the highlight is from the selected row's place, in DIPs.
    pub highlight: f32,
    /// How far the rows are from their places, in DIPs.
    pub rows_shift: f32,
    /// How far what is below the query box has come in, 0 to 1.
    pub arrival: f32,
    pub scroll: usize,
    pub rows: usize,
    /// Each visible row's section, for the headers; see `layout::header_at`.
    pub sections: Vec<u8>,
    pub icons: &'a HashMap<String, Arc<IconPixels>>,
    /// Drawn instead of the results while a surface is open.
    pub surface: Option<SurfaceFrame<'a>>,
    /// The query box is at the bottom and results stack upward.
    pub bottom: bool,
    /// The edge this launcher grew from, for pinning content during a morph.
    pub edge: Edge,
    pub opacity: f32,
    pub dock_opacity: f32,
    /// How much of the dock's light is left on the glass.
    pub dock_light: f32,
    pub content_size: Option<(f32, f32)>,
    /// The launcher is turning into a preview's frame.
    pub cover: Option<Cover>,
    /// The selected row can open in a preview.
    pub preview_hint: bool,
}

/// A fill over the launcher as its window becomes a preview's frame.
pub struct Cover {
    /// The preview's background, as opaque as the frame is near.
    pub fill: D2D1_COLOR_F,
    /// Where the content stays, as the window grows around it.
    pub origin: (f32, f32),
}

pub struct SurfaceFrame<'a> {
    pub widgets: &'a [Widget],
    pub slider_positions: [Option<f32>; 2],
    /// From `nav::layout`, relative to the surface's top-left corner.
    pub rects: &'a [Rect],
    pub focus: usize,
    /// The cursor inside the focused widget, such as an output device.
    pub stop: usize,
    pub scroll: f32,
    /// The height the widgets are shown in; taller ones scroll.
    pub view_h: f32,
}

/// Where the surface's widgets start, in window DIPs.
pub fn surface_origin(bottom: bool, window_h: f32, view_h: f32) -> (f32, f32) {
    (PAD, surface_top(bottom, window_h, view_h))
}

#[cfg(test)]
pub fn surface_width() -> f32 {
    WIDTH - 2.0 * PAD
}

pub fn surface_width_for(width: f32) -> f32 {
    (width - 2.0 * PAD).max(1.0)
}

struct Formats {
    query: IDWriteTextFormat,
    title: IDWriteTextFormat,
    /// Settings keeps the type it was designed with.
    /// Keycaps: 11 px, centered on the cap.
    keys: IDWriteTextFormat,
    /// The key hints at the end of the query box, which start at their left.
    key_hints: IDWriteTextFormat,
    subtitle: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    /// The lock beside a secured Wi-Fi network.
    lock: IDWriteTextFormat,
    /// A results section's title, such as "Apps".
    section: IDWriteTextFormat,
    /// A version after a tile's title, as large as the title but lighter.
    tag: IDWriteTextFormat,
    /// A file's extension, printed on its page icon.
    extension: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    search_glyph: IDWriteTextFormat,
    letter: IDWriteTextFormat,
    value: IDWriteTextFormat,
    small: IDWriteTextFormat,
}

// Layouts survive animation geometry changes; keys include every shaping input.
struct CachedLayout {
    text: String,
    width: f32,
    layout: IDWriteTextLayout,
}

struct CachedTitle {
    text: String,
    width: f32,
    highlights: Vec<(u32, u32)>,
    layout: IDWriteTextLayout,
}

/// The text of one visible result row, kept while the row shows the same result.
#[derive(Default)]
struct RowText {
    title: Option<CachedTitle>,
    subtitle: Option<CachedLayout>,
}

fn cached_layout(
    cached: &mut Option<CachedLayout>,
    dw: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
    width: f32,
    height: f32,
) -> Result<IDWriteTextLayout> {
    if cached.as_ref().is_none_or(|c| c.text != text || c.width != width) {
        let layout = unsafe { dw.CreateTextLayout(&wide(text), format, width, height)? };
        *cached = Some(CachedLayout {
            text: text.into(),
            width,
            layout,
        });
    }
    Ok(cached.as_ref().unwrap().layout.clone())
}

struct Target {
    rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    match_text: ID2D1SolidColorBrush,
    rim: crate::theme::Rim,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    query_layout: Option<CachedLayout>,
    chip_layout: Option<CachedLayout>,
    keys_layout: Option<CachedLayout>,
    rows: Vec<RowText>,
    quick_text: quick::TextCache,
}

struct SearchAssets {
    page: ID2D1PathGeometry,
    page_lines: ID2D1PathGeometry,
    folder: ID2D1PathGeometry,
    stroke: ID2D1StrokeStyle,
    enter: Keycap,
    tab: Keycap,
    /// The word before the Tab keycap, laid out like a keycap's text.
    actions: Keycap,
}

struct Keycap {
    layout: IDWriteTextLayout,
    width: f32,
}

impl Keycap {
    fn new(dw: &IDWriteFactory, format: &IDWriteTextFormat, key: &str) -> Result<Self> {
        unsafe {
            let layout = dw.CreateTextLayout(&wide(key), format, 200.0, 18.0)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let width = metrics.width.ceil() + 12.0;
            layout.SetMaxWidth(width)?;
            Ok(Self { layout, width })
        }
    }
}

impl SearchAssets {
    fn new(d2d: &ID2D1Factory, dw: &IDWriteFactory, keys: &IDWriteTextFormat) -> Result<Self> {
        unsafe {
            let stroke = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_FLAT,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let page = outline(
                d2d,
                &[
                    (
                        &[
                            at(-7.5, -10.0),
                            at(2.5, -10.0),
                            at(7.5, -5.0),
                            at(7.5, 10.0),
                            at(-7.5, 10.0),
                        ],
                        true,
                    ),
                    (&[at(2.5, -10.0), at(2.5, -5.0), at(7.5, -5.0)], false),
                ],
            )?;
            let page_lines = outline(
                d2d,
                &[
                    (&[at(-4.0, 1.0), at(4.0, 1.0)], false),
                    (&[at(-4.0, 4.5), at(2.0, 4.5)], false),
                ],
            )?;
            let folder = outline(
                d2d,
                &[
                    (
                        &[
                            at(-10.0, -7.5),
                            at(-3.0, -7.5),
                            at(-0.5, -4.5),
                            at(10.0, -4.5),
                            at(10.0, 7.5),
                            at(-10.0, 7.5),
                        ],
                        true,
                    ),
                    (&[at(-10.0, -1.5), at(10.0, -1.5)], false),
                ],
            )?;
            Ok(Self {
                page,
                page_lines,
                folder,
                stroke,
                enter: Keycap::new(dw, keys, "Enter")?,
                tab: Keycap::new(dw, keys, "Tab")?,
                actions: Keycap::new(dw, keys, "Actions")?,
            })
        }
    }
}

pub struct Renderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    formats: Formats,
    search: SearchAssets,
    target: Option<Target>,
    dpi: f32,
    input_scroll: f32,
    /// Where the last frame drew each widget's stops, for mouse clicks.
    stops: Vec<(usize, usize, Rect)>,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fonts = Fonts::installed(&dwrite);
            let (ui, icons) = (fonts.text, fonts.icons);
            let formats = Formats {
                query: text_format(&dwrite, ui, 18.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                title: ellipsized(&dwrite, text_format(&dwrite, ui, 14.0, DWRITE_FONT_WEIGHT_MEDIUM)?)?,
                keys: text_format(&dwrite, ui, 11.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                key_hints: text_format(&dwrite, ui, 11.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                subtitle: ellipsized(&dwrite, text_format(&dwrite, ui, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?)?,
                hint: text_format(&dwrite, ui, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                lock: text_format(&dwrite, icons, 13.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                section: text_format(&dwrite, ui, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                tag: text_format(&dwrite, ui, 14.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                extension: text_format(&dwrite, ui, 6.5, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
                glyph: text_format(&dwrite, icons, 16.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                search_glyph: text_format(&dwrite, icons, 17.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                letter: text_format(&dwrite, ui, 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
                value: text_format(&dwrite, fonts.display, 22.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
                small: ellipsized(&dwrite, text_format(&dwrite, ui, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?)?,
            };
            formats.small.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            formats.hint.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            for format in [
                &formats.glyph,
                &formats.search_glyph,
                &formats.letter,
                &formats.keys,
                &formats.extension,
            ] {
                format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            }
            let search = SearchAssets::new(&d2d, &dwrite, &formats.keys)?;
            Ok(Self {
                d2d,
                dwrite,
                search,
                formats,
                target: None,
                dpi: 96.0,
                input_scroll: 0.0,
                stops: Vec::new(),
            })
        }
    }

    pub(crate) fn text_factory(&self) -> &IDWriteFactory {
        &self.dwrite
    }

    /// An independent, on-demand target for the retained Settings window.
    pub fn settings_canvas(
        &mut self,
        hwnd: HWND,
        draw: impl FnOnce(&ID2D1HwndRenderTarget, &IDWriteFactory) -> Result<()>,
    ) -> Result<()> {
        if self.target.is_none() {
            self.target = Some(self.create_target(hwnd)?);
        }
        let Some(target) = &mut self.target else { return Ok(()) };
        let rt = target.rt.clone();
        unsafe {
            rt.BeginDraw();
        }
        let result = draw(&rt, &self.dwrite);
        let end = unsafe { rt.EndDraw(None, None) };
        if end.as_ref().is_err_and(|e| e.code() == D2DERR_RECREATE_TARGET) {
            crate::flicker_log::note(
                crate::flicker_log::Event::TargetLost,
                [crate::flicker_log::LAUNCHER, 0, 0, 0, 0],
            );
            self.target = None;
        }
        result.and(end)
    }

    pub fn forget_icon(&mut self, key: &str) {
        if let Some(target) = &mut self.target {
            target.bitmaps.remove(key);
        }
    }

    pub fn clear_icons(&mut self) {
        if let Some(target) = &mut self.target {
            target.bitmaps.clear();
        }
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi as f32;
        if let Some(t) = &self.target {
            unsafe { t.rt.SetDpi(self.dpi, self.dpi) };
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if let Some(t) = &self.target {
            unsafe {
                let size = t.rt.GetPixelSize();
                if size.width != width || size.height != height {
                    let _ = t.rt.Resize(&D2D_SIZE_U { width, height });
                }
            }
        }
    }

    pub fn draw(
        &mut self,
        hwnd: HWND,
        frame: &Frame,
        mut dock: impl FnMut(&ID2D1HwndRenderTarget, DockPart) -> Result<()>,
    ) -> Result<()> {
        if self.target.is_none() {
            self.target = Some(self.create_target(hwnd)?);
        }
        let target = self.target.as_mut().unwrap();
        // Direct2D requires EndDraw after BeginDraw even if drawing fails.
        let rt = target.rt.clone();
        let result = unsafe {
            rt.BeginDraw();
            self.stops.clear();
            rt.Clear(Some(&frame.palette.background));
            let lit = if frame.dock_light > 0.0 {
                dock(&rt, DockPart::Light)
            } else {
                Ok(())
            };
            crate::theme::paint_rim_with(&rt, &target.brush, frame.palette, &mut target.rim);
            let size = rt.GetSize();
            let (width, height) = frame.content_size.unwrap_or((size.width, size.height));
            let (x, y) = match &frame.cover {
                Some(cover) => cover.origin,
                None => crate::morph::content_offset_on(frame.edge, size.width, size.height, width, height),
            };
            let content = Content { x, y, width, height };
            let layer = |opacity| D2D1_LAYER_PARAMETERS {
                contentBounds: rect(-10000., -10000., 10000., 10000.),
                opacity,
                maskTransform: Matrix3x2::identity(),
                ..Default::default()
            };
            if frame.dock_opacity > 0.0 && frame.dock_opacity < 1.0 {
                rt.PushLayer(&layer(frame.dock_opacity), None);
            }
            let dock_result = if frame.dock_opacity > 0.0 {
                lit.and_then(|()| dock(&rt, DockPart::Row))
            } else {
                lit
            };
            if frame.dock_opacity > 0.0 && frame.dock_opacity < 1.0 {
                rt.PopLayer();
            }
            if frame.opacity > 0.0 && frame.opacity < 1.0 {
                rt.PushLayer(&layer(frame.opacity), None);
            }
            rt.SetTransform(&Matrix3x2::translation(x, y));
            let drawn = if frame.opacity > 0.0 {
                draw_frame(
                    &self.dwrite,
                    &self.formats,
                    &self.search,
                    target,
                    &mut self.input_scroll,
                    frame,
                    content,
                )
                .and_then(|()| {
                    // The query box stays as it is while a panel comes in.
                    let fresh = frame.surface.is_some() && frame.arrival < 1.0;
                    if fresh {
                        let mut below = layer(frame.arrival);
                        below.contentBounds = if frame.bottom {
                            rect(0.0, 0.0, width, height - INPUT_H - 1.0)
                        } else {
                            rect(0.0, INPUT_H + 1.0, width, height)
                        };
                        rt.PushLayer(&below, None);
                    }
                    let drawn = match &frame.surface {
                        Some(surface) => draw_surface(
                            &self.dwrite,
                            &self.formats,
                            target,
                            frame,
                            surface,
                            content.height,
                            &mut self.stops,
                        ),
                        None => Ok(()),
                    };
                    if fresh {
                        rt.PopLayer();
                    }
                    drawn
                })
            } else {
                Ok(())
            };
            rt.SetTransform(&Matrix3x2::identity());
            if frame.opacity > 0.0 && frame.opacity < 1.0 {
                rt.PopLayer();
            }
            if let Some(cover) = &frame.cover {
                target.brush.SetColor(&cover.fill);
                rt.FillRectangle(&rect(0.0, 0.0, size.width, size.height), &target.brush);
            }
            let ended = {
                let _span = crate::util::perf::Span::new("present");
                let mut tag = 0;
                rt.EndDraw(Some(&mut tag), None).inspect_err(|error| {
                    if error.code() != D2DERR_RECREATE_TARGET {
                        crate::draw_guard::failed(tag, error);
                    }
                })
            };
            if ended.is_ok() && drawn.is_ok() && frame.opacity > 0.0 {
                crate::util::perf::present();
            }
            dock_result.and(drawn).and(ended)
        };
        if let Err(e) = &result
            && e.code() == D2DERR_RECREATE_TARGET
        {
            crate::flicker_log::note(
                crate::flicker_log::Event::TargetLost,
                [crate::flicker_log::LAUNCHER, 0, 0, 0, 0],
            );
            self.target = None;
            return Ok(());
        }
        result
    }

    /// The widget and stop drawn at window DIP `(x, y)` in the last frame.
    pub fn stop_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        self.stops
            .iter()
            .find(|(_, _, r)| r.contains(x, y))
            .map(|&(widget, stop, _)| (widget, stop))
    }

    fn create_target(&self, hwnd: HWND) -> Result<Target> {
        unsafe {
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                // At this window size, software rendering takes about 1 ms per frame.
                // Avoiding the GPU driver saves about 30 MB of private memory.
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                // Lets a debug build copy the Settings picture to a file.
                #[cfg(debug_assertions)]
                usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: rc.right as u32,
                    height: rc.bottom as u32,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            crate::util::perf::event("launcher_target_create");
            crate::flicker_log::note(
                crate::flicker_log::Event::TargetMade,
                [crate::flicker_log::LAUNCHER, rc.right, rc.bottom, 0, 0],
            );
            let rt = self.d2d.CreateHwndRenderTarget(&props, &hwnd_props)?;
            rt.SetDpi(self.dpi, self.dpi);
            // Use grayscale text antialiasing because ClearType needs an opaque background.
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let white = D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            };
            Ok(Target {
                brush: rt.CreateSolidColorBrush(&white, None)?,
                accent: rt.CreateSolidColorBrush(&white, None)?,
                match_text: rt.CreateSolidColorBrush(&white, None)?,
                rim: crate::theme::Rim::default(),
                bitmaps: HashMap::new(),
                query_layout: None,
                chip_layout: None,
                keys_layout: None,
                rows: Vec::new(),
                quick_text: quick::TextCache::default(),
                rt,
            })
        }
    }
}

fn weight_axis(value: f32) -> DWRITE_FONT_AXIS_VALUE {
    DWRITE_FONT_AXIS_VALUE {
        axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT,
        value,
    }
}

pub(crate) unsafe fn text_format(
    dw: &IDWriteFactory,
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> Result<IDWriteTextFormat> {
    unsafe {
        let format = dw.CreateTextFormat(
            family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-us"),
        )?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        // Segoe UI Variable has no Medium instance, so DirectWrite draws
        // Semibold for it. Its weight axis gives the real thing.
        if weight == DWRITE_FONT_WEIGHT_MEDIUM
            && let Ok(format) = format.cast::<IDWriteTextFormat3>()
        {
            let _ = format.SetFontAxisValues(&[weight_axis(500.0)]);
        }
        Ok(format)
    }
}

/// The font families Wisp draws with. Windows 10 lacks the Windows 11 fonts,
/// and without an icon font every glyph draws as a box, so each falls back to
/// its Windows 10 counterpart.
#[derive(Clone, Copy)]
pub struct Fonts {
    pub text: PCWSTR,
    pub display: PCWSTR,
    pub icons: PCWSTR,
}

impl Fonts {
    pub fn installed(dw: &IDWriteFactory) -> Fonts {
        let mut collection = None;
        let collection = unsafe { dw.GetSystemFontCollection(&mut collection, false) }
            .ok()
            .and(collection);
        let pick = |preferred: PCWSTR, fallback: PCWSTR| {
            let Some(collection) = &collection else {
                return preferred;
            };
            let (mut index, mut exists) = (0, false.into());
            match unsafe { collection.FindFamilyName(preferred, &mut index, &mut exists) } {
                Ok(()) if !exists.as_bool() => fallback,
                _ => preferred,
            }
        };
        Fonts {
            text: pick(w!("Segoe UI Variable Text"), w!("Segoe UI")),
            display: pick(w!("Segoe UI Variable Display"), w!("Segoe UI")),
            icons: pick(w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")),
        }
    }
}

/// Builds a reusable outline centered at the origin.
unsafe fn outline(factory: &ID2D1Factory, figures: &[(&[Vector2], bool)]) -> Result<ID2D1PathGeometry> {
    unsafe {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        for (points, closed) in figures {
            sink.BeginFigure(points[0], D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLines(&points[1..]);
            sink.EndFigure(if *closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            });
        }
        sink.Close()?;
        Ok(path)
    }
}

fn at(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// The vertical middle of a surface row or card at `top`, `h` tall: a quiet
/// row's or a grid card's own middle, or a taller card's first line.
fn card_middle(widget: &Widget, top: f32, h: f32) -> f32 {
    if widget.quiet {
        top + h.min(ROW_H) / 2.0
    } else if h > crate::surface::quick::ROW {
        top + 24.0
    } else {
        top + h / 2.0
    }
}

unsafe fn ellipsized(dw: &IDWriteFactory, format: IDWriteTextFormat) -> Result<IDWriteTextFormat> {
    unsafe {
        let sign = dw.CreateEllipsisTrimmingSign(&format)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        format.SetTrimming(&trimming, &sign)?;
        Ok(format)
    }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn rounded(r: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    }
}

unsafe fn draw_text(
    rt: &ID2D1RenderTarget,
    text: &str,
    format: &IDWriteTextFormat,
    r: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    with_utf16(text, |text| unsafe {
        rt.DrawText(
            text,
            format,
            &r,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    });
}

unsafe fn caret_x(layout: &IDWriteTextLayout, pos: u32) -> f32 {
    let (mut x, mut y) = (0.0, 0.0);
    let mut metrics = DWRITE_HIT_TEST_METRICS::default();
    unsafe {
        let _ = layout.HitTestTextPosition(pos, false, &mut x, &mut y, &mut metrics);
    }
    x
}

/// Where the launcher's content sits in the window and how large it is, in
/// DIPs. A morph draws it at its full size in a window that is still growing.
#[derive(Clone, Copy)]
struct Content {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

unsafe fn draw_frame(
    dw: &IDWriteFactory,
    fm: &Formats,
    search: &SearchAssets,
    t: &mut Target,
    input_scroll: &mut f32,
    f: &Frame,
    content: Content,
) -> Result<()> {
    unsafe {
        let rt: &ID2D1RenderTarget = &t.rt;
        let p = f.palette;
        let Content {
            x: ox,
            y: oy,
            width,
            height: window_h,
        } = content;
        let brush = &t.brush;
        let accent = &t.accent;
        accent.SetColor(&p.accent);
        t.match_text.SetColor(&p.match_text);

        // The query box is drawn from y = 0 and moved to where it sits.
        let input_y = input_top(window_h, f.bottom);
        rt.SetTransform(&Matrix3x2::translation(ox, oy + input_y));
        let mid = INPUT_H / 2.0;
        brush.SetColor(&p.subtext);
        draw_text(rt, "\u{E721}", &fm.search_glyph, rect(16.0, 0.0, 44.0, INPUT_H), brush);

        let mut text_x = INPUT_TEXT_X;
        if let Some(chip) = f.chip {
            let label = format!("{chip} \u{203A}");
            let layout = cached_layout(&mut t.chip_layout, dw, &fm.hint, &label, 240.0, INPUT_H)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let chip_w = metrics.width + 16.0;
            brush.SetColor(&p.tile);
            rt.FillRoundedRectangle(
                &rounded(rect(text_x, mid - 12.0, text_x + chip_w, mid + 12.0), 6.0),
                brush,
            );
            brush.SetColor(&p.icon);
            draw_text(
                rt,
                &label,
                &fm.hint,
                rect(text_x + 8.0, mid - 12.0, text_x + chip_w - 8.0, mid + 12.0),
                brush,
            );
            text_x += chip_w + 10.0;
        }
        // Quiet key hints at the box's end, once there is something to move through.
        let keys = if f.surface.is_some() {
            "\u{2191}\u{2193} move    \u{2190}\u{2192} adjust    Esc close"
        } else if f.rows > 0 && f.preview_hint {
            "\u{2191}\u{2193} move    Ctrl+Y preview    Esc close"
        } else if f.rows > 0 {
            "\u{2191}\u{2193} move    Esc close"
        } else {
            ""
        };
        let mut text_right = width - 20.0;
        if !keys.is_empty() {
            let layout = cached_layout(&mut t.keys_layout, dw, &fm.key_hints, keys, 400.0, INPUT_H)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            // The query keeps most of the box; hints give way when it is narrow.
            if width - text_x - metrics.width > 360.0 {
                text_right -= metrics.width + 16.0;
                brush.SetColor(&p.subtext);
                rt.DrawTextLayout(
                    Vector2 {
                        X: text_right + 16.0,
                        Y: 0.0,
                    },
                    &layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
        let box_w = text_right - text_x;
        let mut caret_at = text_x;
        if f.text.is_empty() {
            *input_scroll = 0.0;
            // Not whatever the chip or the key hints left in the brush.
            brush.SetColor(&p.subtext);
            draw_text(
                rt,
                f.placeholder,
                &fm.query,
                rect(text_x, 0.0, text_right, INPUT_H),
                brush,
            );
        } else {
            let layout = cached_layout(&mut t.query_layout, dw, &fm.query, f.text, 100_000.0, INPUT_H)?;
            let caret = caret_x(&layout, f.caret);
            // Keep the caret in view when the text is wider than the box.
            if caret - *input_scroll > box_w - 2.0 {
                *input_scroll = caret - box_w + 2.0;
            } else if caret < *input_scroll {
                *input_scroll = caret;
            }
            let origin = text_x - *input_scroll;
            rt.PushAxisAlignedClip(
                &rect(text_x - 2.0, 0.0, text_right + 2.0, INPUT_H),
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            if f.anchor != f.caret {
                let anchor = caret_x(&layout, f.anchor);
                brush.SetColor(&p.text_selection);
                rt.FillRectangle(
                    &rect(
                        origin + caret.min(anchor),
                        mid - 13.0,
                        origin + caret.max(anchor),
                        mid + 13.0,
                    ),
                    brush,
                );
            }
            brush.SetColor(&p.text);
            rt.DrawTextLayout(
                Vector2 { X: origin, Y: 0.0 },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            rt.PopAxisAlignedClip();
            caret_at = origin + caret;
        }
        if f.caret_visible {
            rt.FillRectangle(&rect(caret_at, mid - 12.0, caret_at + 1.5, mid + 12.0), accent);
        }
        rt.SetTransform(&Matrix3x2::translation(ox, oy));

        let divider = if f.bottom { input_y - 1.0 } else { INPUT_H };
        if f.surface.is_some() {
            brush.SetColor(&p.divider);
            rt.FillRectangle(&rect(0.0, divider, width, divider + 1.0), brush);
        } else if f.rows > 0 {
            let _span = crate::util::perf::Span::new("draw_rows");
            brush.SetColor(&p.divider);
            rt.FillRectangle(&rect(0.0, divider, width, divider + 1.0), brush);
            let fresh = f.arrival < 1.0;
            if fresh {
                rt.PushLayer(
                    &D2D1_LAYER_PARAMETERS {
                        contentBounds: if f.bottom {
                            rect(0.0, 0.0, width, divider)
                        } else {
                            rect(0.0, divider + 1.0, width, window_h)
                        },
                        opacity: f.arrival,
                        maskTransform: Matrix3x2::identity(),
                        ..Default::default()
                    },
                    None,
                );
            }
            // One more at either end, for a row on its way out or in.
            if t.rows.len() < f.rows + 2 {
                t.rows.resize_with(f.rows + 2, RowText::default);
            }

            // Beneath every row, as it may be on its way between two.
            if let Some(row) = f.selected.checked_sub(f.scroll).filter(|&row| row < f.rows) {
                let top = row_top(row, &f.sections, window_h, f.bottom) + f.highlight;
                let mid = top + ROW_H / 2.0;
                brush.SetColor(&p.row_selected);
                rt.FillRoundedRectangle(
                    &rounded(rect(PAD, top + 1.0, width - PAD, top + ROW_H - 1.0), 6.0),
                    brush,
                );
                // Inside the row, clear of its rounded corners.
                rt.FillRoundedRectangle(&rounded(rect(PAD + 3.0, mid - 8.0, PAD + 6.0, mid + 8.0), 1.5), accent);
            }

            // A list on the move goes as one, beneath the title at its top.
            let shifted = f.rows_shift != 0.0;
            let place = |row: usize| row_top(row, &f.sections, window_h, f.bottom) + f.rows_shift;
            let highest = if f.bottom { f.rows - 1 } else { 0 };
            let title = |row: usize, top: f32| {
                // As quiet as a hint, over its section's first row.
                brush.SetColor(&p.subtext);
                draw_text(
                    rt,
                    crate::search::Kind::section_title(f.sections[row]),
                    &fm.section,
                    rect(ICON_X, top - HEADER_H + 6.0, width - PAD, top),
                    brush,
                );
            };
            if header_at(&f.sections, highest, f.bottom) {
                title(highest, place(highest) - f.rows_shift);
            }
            if shifted {
                let [a, b] = [0, f.rows - 1].map(|row| place(row) - f.rows_shift);
                rt.PushAxisAlignedClip(
                    &rect(0.0, a.min(b), width, a.max(b) + ROW_H),
                    D2D1_ANTIALIAS_MODE_ALIASED,
                );
            }
            for row in (0..f.rows).filter(|&row| row != highest && header_at(&f.sections, row, f.bottom)) {
                title(row, place(row));
            }

            for slot in if shifted { 0..f.rows + 2 } else { 1..f.rows + 1 } {
                // `row` is the visible row this is, or the one it is next to.
                let row = slot.saturating_sub(1).min(f.rows - 1);
                let Some(index) = (f.scroll + slot).checked_sub(1) else {
                    continue;
                };
                let Some(item) = f.results.get(index) else { break };
                let step = if f.sections[row] != 0 && item.kind.section() != f.sections[row] {
                    ROW_H + HEADER_H
                } else {
                    ROW_H
                };
                let beside = slot as f32 - 1.0 - row as f32;
                let top = place(row) + beside * if f.bottom { -step } else { step };
                let mid = top + ROW_H / 2.0;
                let selected = index == f.selected;

                let icon_rect = rect(ICON_X, mid - ICON / 2.0, ICON_X + ICON, mid + ICON / 2.0);
                let icon = item
                    .icon
                    .as_ref()
                    .and_then(|key| f.icons.get(key).and_then(|px| bitmap(&mut t.bitmaps, rt, key, px)));
                if let Some(icon) = icon {
                    draw_icon(rt, &icon, &icon_rect, 1.0);
                } else {
                    brush.SetColor(&p.tile);
                    rt.FillRoundedRectangle(&rounded(icon_rect, 8.0), brush);
                    match item.kind {
                        Kind::File | Kind::Folder if item.glyph.is_none() => {
                            brush.SetColor(&p.icon);
                            rt.SetTransform(&Matrix3x2::translation(ox + ICON_X + ICON / 2.0, oy + mid));
                            if item.kind == Kind::Folder {
                                rt.DrawGeometry(&search.folder, brush, 1.25, &search.stroke);
                            } else {
                                rt.DrawGeometry(&search.page, brush, 1.25, &search.stroke);
                                let extension = std::path::Path::new(&item.title)
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .filter(|e| !e.is_empty() && e.chars().count() <= 4);
                                if let Some(extension) = extension {
                                    let label = wide(&extension.to_uppercase());
                                    let layout = dw.CreateTextLayout(&label, &fm.extension, 12.0, 8.0)?;
                                    let mut metrics = DWRITE_TEXT_METRICS::default();
                                    layout.GetMetrics(&mut metrics)?;
                                    // Leave room inside the page stroke, even for wide capitals.
                                    if metrics.width > 12.0 {
                                        layout.SetFontSize(
                                            fm.extension.GetFontSize() * 12.0 / metrics.width,
                                            DWRITE_TEXT_RANGE {
                                                startPosition: 0,
                                                length: label.len() as u32,
                                            },
                                        )?;
                                    }
                                    rt.DrawTextLayout(at(-6.0, 0.0), &layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                                } else {
                                    rt.DrawGeometry(&search.page_lines, brush, 1.25, &search.stroke);
                                }
                            }
                            rt.SetTransform(&Matrix3x2::translation(ox, oy));
                        }
                        Kind::App if item.glyph.is_none() => {
                            let letter = item
                                .title
                                .chars()
                                .next()
                                .map(|c| c.to_uppercase().to_string())
                                .unwrap_or_default();
                            brush.SetColor(&p.subtext);
                            draw_text(rt, &letter, &fm.letter, icon_rect, brush);
                        }
                        kind => {
                            let glyph = item.glyph.unwrap_or(match kind {
                                Kind::File => "\u{E8A5}",
                                Kind::Folder => "\u{E8B7}",
                                Kind::Calc => "\u{E8EF}",
                                Kind::Url => "\u{E71B}",
                                Kind::Shell => "\u{E756}",
                                _ => "\u{E774}",
                            });
                            // One quiet color for every glyph; the accent marks matches.
                            brush.SetColor(&p.icon);
                            draw_text(rt, glyph, &fm.glyph, icon_rect, brush);
                        }
                    }
                }

                let more = !f.scoped && item.has_more();
                let hint_w = if selected && more {
                    HINT_W + 44.0 + search.actions.width
                } else {
                    HINT_W
                };
                let text_right = width - PAD - hint_w;
                let title_width = text_right - TEXT_X;
                if t.rows[slot]
                    .title
                    .as_ref()
                    .is_none_or(|c| c.text != item.title || c.width != title_width || c.highlights != item.highlights)
                {
                    let title = dw.CreateTextLayout(&wide(&item.title), &fm.title, title_width, 20.0)?;
                    for &(start, length) in &item.highlights {
                        let range = DWRITE_TEXT_RANGE {
                            startPosition: start,
                            length,
                        };
                        title.SetDrawingEffect(&t.match_text.cast::<windows::core::IUnknown>()?, range)?;
                        title.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range)?;
                        // The format's weight axis outranks the weight above.
                        if let Ok(layout) = title.cast::<IDWriteTextLayout4>() {
                            let _ = layout.SetFontAxisValues(&[weight_axis(650.0)], range);
                        }
                    }
                    t.rows[slot].title = Some(CachedTitle {
                        text: item.title.clone(),
                        width: title_width,
                        highlights: item.highlights.clone(),
                        layout: title,
                    });
                }
                let title = &t.rows[slot].title.as_ref().unwrap().layout;
                let title_top = if item.subtitle.is_empty() {
                    mid - 10.0
                } else {
                    mid - 19.0
                };
                brush.SetColor(&p.text);
                rt.DrawTextLayout(
                    Vector2 {
                        X: TEXT_X,
                        Y: title_top,
                    },
                    title,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                if !item.subtitle.is_empty() {
                    // Kept like the title: a path is long, and cutting it
                    // short with an ellipsis is the row's costliest text.
                    let subtitle = cached_layout(
                        &mut t.rows[slot].subtitle,
                        dw,
                        &fm.subtitle,
                        &item.subtitle,
                        title_width,
                        17.0,
                    )?;
                    brush.SetColor(&p.subtext);
                    rt.DrawTextLayout(at(TEXT_X, mid + 1.0), &subtitle, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }

                if selected && !item.enter_label().is_empty() {
                    // "Open [Enter]", then "Actions [Tab]" when the item has more to show.
                    let mut right = width - PAD - 14.0;
                    if more {
                        keycap(&search.tab, rt, brush, p, right, mid);
                        right -= search.tab.width;
                        brush.SetColor(&p.icon);
                        rt.DrawTextLayout(
                            at(right - search.actions.width, mid - 9.0),
                            &search.actions.layout,
                            brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                        right -= search.actions.width + 14.0;
                    }
                    keycap(&search.enter, rt, brush, p, right, mid);
                    right -= search.enter.width + 6.0;
                    brush.SetColor(&p.icon);
                    draw_text(
                        rt,
                        item.enter_label(),
                        &fm.hint,
                        rect(width - PAD - hint_w, top, right, top + ROW_H),
                        brush,
                    );
                }
            }
            if shifted {
                rt.PopAxisAlignedClip();
            }

            if f.results.len() > f.rows {
                // Rows run upward at the bottom, so the track does too.
                let track_top = row_top(if f.bottom { f.rows - 1 } else { 0 }, &f.sections, window_h, f.bottom);
                let track_h = rows_h(&f.sections);
                // From the bottom, the top row's header is above the track.
                let track_top = if f.bottom && header_at(&f.sections, f.rows - 1, true) {
                    track_top - HEADER_H
                } else {
                    track_top
                        - if header_at(&f.sections, 0, false) {
                            HEADER_H
                        } else {
                            0.0
                        }
                };
                let thumb_h = (track_h * f.rows as f32 / f.results.len() as f32).max(24.0);
                let max_scroll = (f.results.len() - f.rows) as f32;
                let behind = f.rows_shift / if f.bottom { ROW_H } else { -ROW_H };
                let progress = ((f.scroll as f32 + behind) / max_scroll).clamp(0.0, 1.0);
                let progress = if f.bottom { 1.0 - progress } else { progress };
                let thumb_top = track_top + (track_h - thumb_h) * progress;
                brush.SetColor(&p.scrollbar);
                rt.FillRoundedRectangle(
                    &rounded(rect(width - 5.0, thumb_top, width - 2.5, thumb_top + thumb_h), 1.25),
                    brush,
                );
            }
            if fresh {
                rt.PopLayer();
            }
        }

        Ok(())
    }
}

/// A keycap ending at `right`, centered on `mid`.
unsafe fn keycap(
    key: &Keycap,
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    p: &Palette,
    right: f32,
    mid: f32,
) {
    unsafe {
        let cap = rect(right - key.width, mid - 9.0, right, mid + 9.0);
        brush.SetColor(&p.background_solid);
        rt.FillRoundedRectangle(&rounded(cap, 4.0), brush);
        brush.SetColor(&D2D1_COLOR_F { a: 0.14, ..p.text });
        rt.DrawRoundedRectangle(
            &rounded(
                rect(cap.left + 0.5, cap.top + 0.5, cap.right - 0.5, cap.bottom - 0.5),
                3.5,
            ),
            brush,
            1.0,
            None,
        );
        brush.SetColor(&p.icon);
        rt.DrawTextLayout(at(cap.left, cap.top), &key.layout, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
    }
}

/// A slider's thumb: a light disc with a soft hairline ring and a colored center.
unsafe fn knob(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    p: &Palette,
    center: &D2D1_COLOR_F,
    at: Vector2,
    radius: f32,
) {
    unsafe {
        let disc = |r: f32| D2D1_ELLIPSE {
            point: at,
            radiusX: r,
            radiusY: r,
        };
        brush.SetColor(&D2D1_COLOR_F { a: 0.16, ..p.text });
        rt.FillEllipse(&disc(radius + 1.0), brush);
        brush.SetColor(&p.background_solid);
        rt.FillEllipse(&disc(radius), brush);
        brush.SetColor(center);
        rt.FillEllipse(&disc(radius / 2.0), brush);
    }
}

fn d2d(r: &Rect, dx: f32, dy: f32) -> D2D_RECT_F {
    rect(r.x + dx, r.y + dy, r.x + r.w + dx, r.bottom() + dy)
}

/// Draws a surface's widgets as tiles below the query box.
unsafe fn draw_surface(
    dw: &IDWriteFactory,
    fm: &Formats,
    t: &mut Target,
    f: &Frame,
    s: &SurfaceFrame,
    window_h: f32,
    stops: &mut Vec<(usize, usize, Rect)>,
) -> Result<()> {
    unsafe {
        let rt: &ID2D1RenderTarget = &t.rt;
        let p = f.palette;
        let brush = &t.brush;
        let accent = &t.accent;
        let (ox, oy) = if f.edge.vertical() {
            surface_origin(f.bottom, window_h, s.view_h)
        } else {
            (PAD, if f.bottom { LIST_PAD } else { LIST_TOP })
        };
        let view_h = s.view_h;
        let dy = oy - s.scroll;
        rt.PushAxisAlignedClip(
            &rect(0.0, oy - 2.0, f.width, oy + view_h + 2.0),
            D2D1_ANTIALIAS_MODE_ALIASED,
        );
        if s.widgets.is_empty() {
            brush.SetColor(&p.subtext);
            draw_text(
                rt,
                "Nothing matches",
                &fm.small,
                rect(ox, oy, ox + surface_width_for(f.width), oy + 48.0),
                brush,
            );
        }
        for (index, (widget, r)) in s.widgets.iter().zip(s.rects).enumerate() {
            if r.bottom() + dy < oy || r.y + dy > oy + view_h {
                continue;
            }
            if widget.quick.is_some() {
                quick::draw(
                    dw,
                    fm,
                    rt,
                    brush,
                    accent,
                    &mut t.quick_text,
                    &mut t.bitmaps,
                    f,
                    s,
                    index,
                    widget,
                    r,
                    (ox, dy),
                    stops,
                )?;
                continue;
            }
            let focused = index == s.focus;
            let tile = d2d(r, ox, dy);
            let (left, top, right) = (tile.left, tile.top, tile.right);
            if focused || !widget.quiet {
                brush.SetColor(if focused { &p.row_selected } else { &p.tile });
                rt.FillRoundedRectangle(&rounded(tile, 8.0), brush);
            }
            if focused {
                // As in the results: a filled row and an accent bar on the middle of
                // a row or card, or beside a taller card's first line.
                let line = card_middle(widget, top, r.h);
                rt.FillRoundedRectangle(
                    &rounded(rect(left + 3.0, line - 8.0, left + 6.0, line + 8.0), 1.5),
                    accent,
                );
            }
            if widget.quiet
                && matches!(
                    widget.input,
                    Input::Info { .. } | Input::Link { .. } | Input::Toggle { .. }
                )
            {
                let end = right - 12.0;
                // Quiet rows are as tall as a result row; text sits on its middle.
                let line = top + (r.h.min(ROW_H) - 44.0) / 2.0;
                if widget.footer {
                    brush.SetColor(&p.subtext);
                    draw_text(
                        rt,
                        &widget.label,
                        &fm.title,
                        rect(left + 12.0, line + 11.0, end, line + 33.0),
                        brush,
                    );
                    if !widget.detail.is_empty() {
                        draw_text(
                            rt,
                            &widget.detail,
                            &fm.subtitle,
                            rect(left + 12.0, line + 35.0, end, line + 57.0),
                            brush,
                        );
                    }
                    continue;
                }
                let label_end = left + r.w * 0.48;
                brush.SetColor(&p.text);
                draw_text(
                    rt,
                    &widget.label,
                    &fm.title,
                    rect(left + 12.0, line + 11.0, label_end, line + 33.0),
                    brush,
                );
                brush.SetColor(&p.subtext);
                match &widget.input {
                    Input::Toggle { on, .. } => {
                        draw_text(
                            rt,
                            &widget.detail,
                            &fm.hint,
                            rect(label_end, line + 11.0, end - 48.0, line + 33.0),
                            brush,
                        );
                        let pill = rect(end - 36.0, line + 13.0, end, line + 31.0);
                        if *on {
                            rt.FillRoundedRectangle(&rounded(pill, 9.0), accent);
                        } else {
                            brush.SetColor(&p.scrollbar);
                            rt.FillRoundedRectangle(&rounded(pill, 9.0), brush);
                        }
                        brush.SetColor(if *on { &p.background_solid } else { &p.icon });
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 {
                                    X: if *on { end - 9.0 } else { end - 27.0 },
                                    Y: line + 22.0,
                                },
                                radiusX: 6.0,
                                radiusY: 6.0,
                            },
                            brush,
                        );
                        brush.SetColor(&p.divider);
                        rt.FillRectangle(&rect(left + 12.0, tile.bottom - 1.0, end, tile.bottom), brush);
                    }
                    Input::Info { value } => {
                        let detail: Cow<str> = if widget.detail.is_empty() {
                            value.into()
                        } else {
                            format!("{} \u{b7} {value}", widget.detail).into()
                        };
                        draw_text(
                            rt,
                            &detail,
                            &fm.hint,
                            rect(label_end, line + 11.0, end, line + 33.0),
                            brush,
                        );
                    }
                    Input::Link { action } => {
                        let opens_view = matches!(
                            action,
                            crate::search::Action::Command(crate::commands::Command::RadioView(_))
                        );
                        let detail: Cow<str> = if opens_view {
                            format!("{}  \u{203a}", widget.detail).into()
                        } else {
                            widget.detail.as_str().into()
                        };
                        // A network's signal strength, as an icon at the row's end.
                        let strength = !opens_view && crate::commands::glyph::WIFI_STRENGTH.contains(&widget.glyph);
                        let detail_end = if strength {
                            brush.SetColor(&p.icon);
                            draw_text(
                                rt,
                                widget.glyph,
                                &fm.glyph,
                                rect(end - 20.0, line + 12.0, end, line + 32.0),
                                brush,
                            );
                            // The lock has its own column, so every lock lines up.
                            if widget.locked {
                                draw_text(
                                    rt,
                                    "\u{E72E}",
                                    &fm.lock,
                                    rect(end - 46.0, line + 12.0, end - 30.0, line + 32.0),
                                    brush,
                                );
                            }
                            brush.SetColor(&p.subtext);
                            end - 54.0
                        } else {
                            end
                        };
                        draw_text(
                            rt,
                            &detail,
                            &fm.hint,
                            rect(label_end, line + 11.0, detail_end, line + 33.0),
                            brush,
                        );
                    }
                    _ => {}
                }
                if let Some(password) = &widget.editor {
                    brush.SetColor(&p.divider);
                    rt.DrawRoundedRectangle(
                        &rounded(rect(left + 12.0, line + 45.0, end, line + 81.0), 6.0),
                        brush,
                        1.0,
                        None,
                    );
                    brush.SetColor(&p.subtext);
                    draw_text(
                        rt,
                        password,
                        &fm.subtitle,
                        rect(left + 22.0, line + 51.0, end - 10.0, line + 75.0),
                        brush,
                    );
                }
                continue;
            }

            // Sliders and media are laid out for 52 DIPs; they sit on the
            // middle of their taller grid row.
            let top = top
                + if matches!(widget.input, Input::Slider { .. } | Input::Buttons { .. }) {
                    ((r.h - ROW_H) / 2.0).max(0.0)
                } else {
                    0.0
                };
            // The icon or glyph, then the label and detail.
            let mid = card_middle(widget, tile.top, r.h);
            let icon_rect = rect(left + 12.0, mid - 12.0, left + 36.0, mid + 12.0);
            let icon = widget
                .icon
                .as_ref()
                .and_then(|key| f.icons.get(key).and_then(|px| bitmap(&mut t.bitmaps, rt, key, px)));
            let active = match &widget.input {
                Input::Toggle { on, .. } => *on,
                Input::Slider { muted, .. } => !muted,
                _ => true,
            };
            if let Some(icon) = icon {
                draw_icon(rt, &icon, &icon_rect, 1.0);
            } else {
                // A quiet 32 px tile, as for the launcher's results.
                brush.SetColor(&p.tile);
                rt.FillRoundedRectangle(
                    &rounded(rect(left + 8.0, mid - 16.0, left + 40.0, mid + 16.0), 8.0),
                    brush,
                );
                brush.SetColor(if active { &p.icon } else { &p.subtext });
                draw_text(rt, widget.glyph, &fm.glyph, icon_rect, brush);
            }
            let text_x = left + 48.0;

            match &widget.input {
                Input::Disabled => {
                    brush.SetColor(&p.subtext);
                    draw_text(
                        rt,
                        &widget.label,
                        &fm.title,
                        rect(text_x, top + 10.0, right - 12.0, top + 32.0),
                        brush,
                    );
                    draw_text(
                        rt,
                        &widget.detail,
                        &fm.subtitle,
                        rect(text_x, top + 32.0, right - 12.0, top + 54.0),
                        brush,
                    );
                }
                Input::Info { value } => {
                    brush.SetColor(&p.subtext);
                    let label: Cow<str> = if widget.detail.is_empty() {
                        widget.label.as_str().into()
                    } else {
                        format!("{} · {}", widget.label, widget.detail).into()
                    };
                    draw_text(
                        rt,
                        &label,
                        &fm.subtitle,
                        rect(text_x, top + 10.0, right - 12.0, top + 28.0),
                        brush,
                    );
                    brush.SetColor(&p.text);
                    draw_text(
                        rt,
                        value,
                        &fm.value,
                        rect(text_x, top + 28.0, right - 12.0, top + 60.0),
                        brush,
                    );
                }
                Input::Toggle { on, .. } => {
                    let switch_right = right - 14.0;
                    brush.SetColor(&p.text);
                    draw_text(
                        rt,
                        &widget.label,
                        &fm.title,
                        rect(text_x, top + 13.0, switch_right - 46.0, top + 33.0),
                        brush,
                    );
                    brush.SetColor(&p.subtext);
                    draw_text(
                        rt,
                        &widget.detail,
                        &fm.subtitle,
                        rect(text_x, top + 35.0, switch_right - 46.0, top + 53.0),
                        brush,
                    );
                    let mid = top + r.h / 2.0;
                    let pill = rect(switch_right - 36.0, mid - 9.0, switch_right, mid + 9.0);
                    if *on {
                        rt.FillRoundedRectangle(&rounded(pill, 9.0), accent);
                    } else {
                        brush.SetColor(&p.scrollbar);
                        rt.FillRoundedRectangle(&rounded(pill, 9.0), brush);
                    }
                    let knob_x = if *on { pill.right - 9.0 } else { pill.left + 9.0 };
                    brush.SetColor(if *on { &p.background_solid } else { &p.icon });
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: knob_x, Y: mid },
                            radiusX: 6.0,
                            radiusY: 6.0,
                        },
                        brush,
                    );
                }
                Input::Slider { value, muted, .. } => {
                    let label: Cow<str> = if *muted {
                        format!("{} · Muted", widget.label).into()
                    } else if widget.detail.is_empty() {
                        widget.label.as_str().into()
                    } else {
                        format!("{} · {}", widget.label, widget.detail).into()
                    };
                    brush.SetColor(&p.text);
                    draw_text(
                        rt,
                        &label,
                        &fm.title,
                        rect(text_x, top + 8.0, right - 64.0, top + 28.0),
                        brush,
                    );
                    brush.SetColor(&p.icon);
                    draw_text(
                        rt,
                        &format!("{value}%"),
                        &fm.hint,
                        rect(right - 64.0, top + 8.0, right - 16.0, top + 28.0),
                        brush,
                    );
                    let (x0, x1) = nav::slider_track(r, false);
                    let (x0, x1) = (x0 + ox, x1 + ox);
                    let y = top + 40.0;
                    brush.SetColor(&p.scrollbar);
                    rt.FillRoundedRectangle(&rounded(rect(x0, y - 2.0, x1, y + 2.0), 2.0), brush);
                    let at = x0 + (x1 - x0) * (*value).min(100) as f32 / 100.0;
                    if *muted {
                        brush.SetColor(&p.subtext);
                        rt.FillRoundedRectangle(&rounded(rect(x0, y - 2.0, at, y + 2.0), 2.0), brush);
                    } else {
                        rt.FillRoundedRectangle(&rounded(rect(x0, y - 2.0, at, y + 2.0), 2.0), accent);
                    }
                    let center = if *muted { &p.subtext } else { &p.accent };
                    knob(
                        rt,
                        brush,
                        p,
                        center,
                        Vector2 { X: at, Y: y },
                        if focused { 9.0 } else { 8.0 },
                    );
                }
                Input::Choice { options, selected } => {
                    brush.SetColor(&p.text);
                    draw_text(
                        rt,
                        &widget.label,
                        &fm.title,
                        rect(text_x, top + 14.0, right - 12.0, top + 34.0),
                        brush,
                    );
                    let names: Vec<&str> = options.iter().map(|(name, _)| name.as_str()).collect();
                    for (stop, (chip, name)) in nav::chip_rects(r, &names).iter().zip(&names).enumerate() {
                        let c = d2d(chip, ox, dy);
                        if focused && stop == s.stop {
                            brush.SetColor(&p.scrollbar);
                            rt.FillRoundedRectangle(&rounded(c, 6.0), brush);
                        }
                        let border = if stop == *selected { accent } else { brush };
                        brush.SetColor(&p.divider);
                        rt.DrawRoundedRectangle(
                            &rounded(rect(c.left + 0.5, c.top + 0.5, c.right - 0.5, c.bottom - 0.5), 6.0),
                            border,
                            1.0,
                            None,
                        );
                        let text = rect(c.left + 8.0, c.top, c.right - 8.0, c.bottom);
                        if stop == *selected {
                            draw_text(rt, name, &fm.small, text, accent);
                        } else {
                            brush.SetColor(&p.text);
                            draw_text(rt, name, &fm.small, text, brush);
                        }
                        stops.push((
                            index,
                            stop,
                            Rect {
                                x: c.left,
                                y: c.top,
                                w: chip.w,
                                h: chip.h,
                            },
                        ));
                    }
                }
                Input::Buttons { buttons } => {
                    let buttons_w = buttons.len() as f32 * 40.0;
                    let text_right = right - 16.0 - buttons_w;
                    brush.SetColor(&p.text);
                    draw_text(
                        rt,
                        &widget.label,
                        &fm.title,
                        rect(text_x, mid - 19.0, text_right, mid + 1.0),
                        brush,
                    );
                    brush.SetColor(&p.subtext);
                    draw_text(
                        rt,
                        &widget.detail,
                        &fm.subtitle,
                        rect(text_x, mid + 1.0, text_right, mid + 18.0),
                        brush,
                    );
                    let mid = top + ROW_H.min(r.h) / 2.0;
                    for (stop, (glyph, _)) in buttons.iter().enumerate() {
                        let x = text_right + 8.0 + stop as f32 * 40.0;
                        let button = rect(x, mid - 16.0, x + 32.0, mid + 16.0);
                        if focused && stop == s.stop {
                            brush.SetColor(&p.scrollbar);
                            rt.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: Vector2 { X: x + 16.0, Y: mid },
                                    radiusX: 16.0,
                                    radiusY: 16.0,
                                },
                                brush,
                            );
                        }
                        brush.SetColor(&p.text);
                        draw_text(rt, glyph, &fm.glyph, button, brush);
                        stops.push((
                            index,
                            stop,
                            Rect {
                                x,
                                y: mid - 16.0,
                                w: 32.0,
                                h: 32.0,
                            },
                        ));
                    }
                }
                Input::Link { .. } => {
                    // One line sits on the card's middle; two share it.
                    let label_y = if widget.detail.is_empty() {
                        mid - 10.0
                    } else {
                        mid - 21.0
                    };
                    brush.SetColor(&p.text);
                    draw_text(
                        rt,
                        &widget.label,
                        &fm.title,
                        rect(text_x, label_y, right - 32.0, label_y + 20.0),
                        brush,
                    );
                    brush.SetColor(&p.subtext);
                    draw_text(
                        rt,
                        &widget.detail,
                        &fm.subtitle,
                        rect(text_x, mid + 1.0, right - 32.0, mid + 19.0),
                        brush,
                    );
                    draw_text(
                        rt,
                        "\u{E76C}",
                        &fm.glyph,
                        rect(right - 28.0, mid - 10.0, right - 12.0, mid + 10.0),
                        brush,
                    );
                }
            }
        }
        rt.PopAxisAlignedClip();

        let content = nav::content_height(s.rects);
        if content > view_h {
            let thumb_h = (view_h * view_h / content).max(24.0);
            let thumb_top = oy + (view_h - thumb_h) * (s.scroll / (content - view_h));
            brush.SetColor(&p.scrollbar);
            let x = f.width - 5.0;
            rt.FillRoundedRectangle(&rounded(rect(x, thumb_top, x + 2.5, thumb_top + thumb_h), 1.25), brush);
        }
        Ok(())
    }
}

/// Caches Direct2D bitmaps per render target; a new target needs new bitmaps.
unsafe fn bitmap(
    cache: &mut HashMap<String, ID2D1Bitmap>,
    rt: &ID2D1RenderTarget,
    key: &str,
    px: &IconPixels,
) -> Option<ID2D1Bitmap> {
    if let Some(bitmap) = cache.get(key) {
        return Some(bitmap.clone());
    }
    let bitmap = bitmap_from_pixels(rt, px)?;
    // A long search session can see thousands of distinct file icons.
    if cache.len() >= 2048 {
        cache.clear();
    }
    cache.insert(key.to_string(), bitmap.clone());
    Some(bitmap)
}

pub(crate) fn bitmap_from_pixels(rt: &ID2D1RenderTarget, px: &IconPixels) -> Option<ID2D1Bitmap> {
    // CreateBitmap reads `width * height` BGRA pixels from `bgra`, however
    // many are there.
    if px.bgra.len() < px.width as usize * px.height as usize * 4 {
        return None;
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: px.width,
                height: px.height,
            },
            Some(px.bgra.as_ptr().cast()),
            px.width * 4,
            &props,
        )
        .ok()
    }
}

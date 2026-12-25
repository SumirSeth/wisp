//! Small Direct2D renderer, separate from the launcher's renderer.

use super::calendar::Card;
use super::logic::Part;
use super::status::Status;
use super::tray::Shown;
use super::{AppExit, Item, TrayExit, TrayMotion, logic, motion};
use crate::indexer::IconPixels;
use crate::theme::Palette;
use crate::tray_host::Key;
use crate::util::with_utf16;
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT};
use windows::Win32::Graphics::Direct2D::{Common::*, *};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetForegroundWindow};
use windows::core::{PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

/// Vertical layout, in DIPs, shared by the app slots and the status parts.
/// Icons sit a little above center to leave room for the running indicator.
use super::logic::{ICON_CENTER_Y, INDICATOR_TOP, TILE_BOTTOM, TILE_RADIUS, TILE_TOP};
const UPPER: (f32, f32) = (8.0, 29.0);
const LOWER: (f32, f32) = (28.0, 48.0);

/// How an app's windows are shown in the hover popup.
pub enum WindowRows<'a> {
    /// Titles in columns.
    Titles(logic::ListGrid),
    Previews {
        thumbnails: &'a super::thumbnails::Thumbnails,
        closable: bool,
    },
}

struct Target {
    rt: ID2D1HwndRenderTarget,
    factory: ID2D1Factory,
    brush: ID2D1SolidColorBrush,
    /// The rim's brush, kept from one frame to the next.
    rim: crate::theme::Rim,
    leak: Option<LeakBitmap>,
    bitmaps: HashMap<String, (Arc<IconPixels>, ID2D1Bitmap)>,
    shield_bitmap: Option<(Arc<IconPixels>, ID2D1Bitmap)>,
    /// Notification-area icons, by their tray identity.
    tray: HashMap<Key, (Arc<IconPixels>, ID2D1Bitmap)>,
    /// Card images, by plugin and view revision.
    art: HashMap<crate::plugins::SectionKey, (crate::plugins::Revision, ID2D1BitmapBrush)>,
    plugin_icons: HashMap<(crate::plugins::Id, u16, bool), PluginBitmap>,
    /// A card's or button's graph geometry, by section and part, rebuilt only
    /// when its view or layout changes.
    card_graphs: HashMap<(crate::plugins::SectionKey, u8), CardGraph>,
    /// A compact card's art bitmap and rounded mask, rebuilt only when its
    /// view or size changes.
    compact_art: HashMap<crate::plugins::SectionKey, CompactArt>,
    /// Installed app IDs that plugin app IDs resolved to, for the app list
    /// they were resolved against, so paints never search the list.
    app_ids: AppIds,
    size: D2D_SIZE_U,
}

#[derive(Default)]
struct AppIds {
    list: (usize, usize),
    resolved: HashMap<String, Option<String>>,
}

impl AppIds {
    const MAX_ENTRIES: usize = 1_024;

    fn resolve(&mut self, apps: &[crate::indexer::AppEntry], id: &str) -> Option<&str> {
        let list = (apps.as_ptr() as usize, apps.len());
        if self.list != list {
            self.list = list;
            self.resolved.clear();
        }
        if !self.resolved.contains_key(id) {
            if self.resolved.len() >= Self::MAX_ENTRIES {
                self.resolved.clear();
            }
            let found = crate::indexer::find_app(apps, id, "").map(|app| app.id.clone());
            self.resolved.insert(id.to_owned(), found);
        }
        self.resolved.get(id)?.as_deref()
    }
}

#[test]
fn plugin_app_id_cache_has_a_capacity_limit() {
    let mut ids = AppIds::default();
    let apps = [crate::indexer::AppEntry {
        shortcut: None,
        name: "Example".into(),
        aliases: Vec::new(),
        id: "Example.App".into(),
        path: None,
        location: None,
    }];
    for index in 0..AppIds::MAX_ENTRIES {
        assert!(ids.resolve(&apps, &format!("Uninstalled.App.{index}")).is_none());
    }
    assert_eq!(ids.resolved.len(), AppIds::MAX_ENTRIES);
    assert_eq!(ids.resolve(&apps, "Example.App"), Some("Example.App"));
    assert_eq!(ids.resolved.len(), 1);
}

struct CompactArt {
    revision: crate::plugins::Revision,
    bitmap: ID2D1Bitmap,
    bounds: [f32; 4],
    geometry: ID2D1Geometry,
}

struct CardGraph {
    revision: crate::plugins::Revision,
    bounds: [f32; 4],
    scale: f32,
    line: ID2D1PathGeometry,
    area: ID2D1PathGeometry,
}

struct PluginBitmap {
    source: Weak<crate::plugins::Bitmap>,
    tint: [u8; 3],
    bitmap: ID2D1Bitmap,
}

struct Formats {
    /// A fallback tile's initial.
    letter: IDWriteTextFormat,
    time: IDWriteTextFormat,
    side_time: std::cell::OnceCell<IDWriteTextFormat>,
    /// Measures the status slots, so their widths stay as they were.
    small: IDWriteTextFormat,
    tray_label: std::cell::OnceCell<IDWriteTextFormat>,
    /// The date and the status values: 11 px.
    value: IDWriteTextFormat,
    /// Segoe Fluent Icons, for the search button and the status glyphs.
    search: IDWriteTextFormat,
    chevron: IDWriteTextFormat,
    matrix: IDWriteTextFormat,
    status_icon: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    badge: IDWriteTextFormat,
    /// A badge's count, in the text font so digits draw.
    badge_text: IDWriteTextFormat,
    /// Tooltips: left-aligned and wrapping.
    tip: IDWriteTextFormat,
    /// One line of the window list, clipped at the card's edge.
    row: IDWriteTextFormat,
    /// Thumbnail titles, shortened with an ellipsis when they overrun.
    thumb_row: IDWriteTextFormat,
    /// The clock card's month, its weekday headings and its right-hand column.
    card_title: IDWriteTextFormat,
    /// A plugin card's two lines, cut short with an ellipsis.
    plugin_title: IDWriteTextFormat,
    plugin_subtitle: IDWriteTextFormat,
    /// A hover card's title, scrolling or trimmed, its quiet lines and times.
    hover_title: IDWriteTextFormat,
    hover_title_trimmed: IDWriteTextFormat,
    hover_line: IDWriteTextFormat,
    hover_time: IDWriteTextFormat,
    hover_time_right: IDWriteTextFormat,
    card_head: IDWriteTextFormat,
    card_right: IDWriteTextFormat,
}

/// Taskbar-style chevron: up/down on the bottom dock, left/right on a side dock.
/// Closed, the chevron points away from the dock's edge, where the flyout
/// opens; open, it points back toward the edge.
fn chevron_glyph(open: bool, edge: logic::Edge) -> &'static str {
    use logic::Edge;
    const UP: &str = "\u{E70E}";
    const DOWN: &str = "\u{E70D}";
    const LEFT: &str = "\u{E76B}";
    const RIGHT: &str = "\u{E76C}";
    match (edge, open) {
        (Edge::Bottom, false) => UP,
        (Edge::Bottom, true) => DOWN,
        (Edge::Left, false) | (Edge::Right, true) => RIGHT,
        (Edge::Left, true) | (Edge::Right, false) => LEFT,
    }
}

/// The factories, fonts and text formats every dock window draws with. The
/// dock and its popups share one set on the UI thread.
struct Shared {
    factory: ID2D1Factory,
    dw: IDWriteFactory,
    text_font: PCWSTR,
    display_font: PCWSTR,
    icon_font: PCWSTR,
    /// By font scale: the dock's icon size sets one, the popups use 1.
    formats: std::cell::RefCell<HashMap<u32, std::rc::Rc<Formats>>>,
}

impl Shared {
    fn get() -> Result<std::rc::Rc<Shared>> {
        // Never dropped: the set lives as long as Wisp, and releasing it
        // while the process exits crashed in Direct2D's teardown.
        thread_local! {
            static SHARED: std::mem::ManuallyDrop<std::cell::OnceCell<std::rc::Rc<Shared>>> =
                const { std::mem::ManuallyDrop::new(std::cell::OnceCell::new()) };
        }
        SHARED.with(|cell| {
            if let Some(shared) = cell.get() {
                return Ok(shared.clone());
            }
            let shared = unsafe {
                let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                let fonts = crate::render::Fonts::installed(&dw);
                std::rc::Rc::new(Shared {
                    factory,
                    dw,
                    text_font: fonts.text,
                    display_font: fonts.display,
                    icon_font: fonts.icons,
                    formats: Default::default(),
                })
            };
            Ok(cell.get_or_init(|| shared).clone())
        })
    }

    fn formats(&self, scale: f32) -> Result<std::rc::Rc<Formats>> {
        if let Some(formats) = self.formats.borrow().get(&scale.to_bits()) {
            return Ok(formats.clone());
        }
        let formats = std::rc::Rc::new(create_formats(
            &self.dw,
            self.text_font,
            self.display_font,
            self.icon_font,
            scale,
        )?);
        self.formats.borrow_mut().insert(scale.to_bits(), formats.clone());
        Ok(formats)
    }
}

pub struct Renderer {
    shared: std::rc::Rc<Shared>,
    formats: std::rc::Rc<Formats>,
    format_scale: f32,
    target: Option<Target>,
    shared_target: Option<Target>,
    percent_width: Option<f32>,
}

pub struct Frame<'a> {
    pub(super) now: Instant,
    pub layout: logic::RowLayout<'a>,
    pub plugins: &'a crate::plugins::Host,
    pub edge: logic::Edge,
    pub dpi: u32,
    pub palette: &'a Palette,
    /// Light spilling onto the glass from just past its inner edge.
    pub leak: Option<&'a crate::theme::Leak>,
    pub items: &'a [Item],
    pub(super) buttons: Option<&'a [super::presenter::Button]>,
    pub(super) app_motion: &'a HashMap<Option<String>, motion::Motion>,
    pub(super) app_exits: &'a [AppExit],
    pub icons: &'a HashMap<String, Arc<IconPixels>>,
    pub apps: &'a [crate::indexer::AppEntry],
    pub shield: &'a Option<Arc<IconPixels>>,
    pub attention: &'a logic::AttentionTracker,
    pub animations_enabled: bool,
    pub hover_levels: &'a [crate::motion::Tween],
    pub app_icon_size: f32,
    pub layout_scale: f32,
    pub scroll: usize,
    pub status: &'a Status,
    pub radios: &'a super::status::Radios,
    pub hover_part: Option<Part>,
    pub hover_part_level: crate::motion::Tween,
    /// Every shown notification icon, and which of them sit in the dock.
    pub tray: &'a [Shown],
    pub(super) tray_motion: &'a HashMap<Key, TrayMotion>,
    pub(super) tray_exits: &'a [TrayExit],
    pub inline: &'a [usize],
    pub flyout_open: bool,
    /// The dragged card's offset, in DIPs, while it is dragged or settling.
    pub swipe: Option<(crate::plugins::SectionKey, f32)>,
    /// The held item's lift, from 0 at rest to 1 raised, while a reorder waits.
    pub lift: Option<(&'a super::LiftId, f32)>,
    /// Plugin sections whose place is closing.
    pub(super) leaving: &'a [super::Leaving],
    /// The row before the last change, for the built-in sections it took away.
    pub(super) left_row: Option<logic::RowLayout<'a>>,
    pub(super) card_fades: &'a [super::CardFade],
}

/// The notification-area flyout.
pub struct FlyoutFrame<'a> {
    pub dpi: u32,
    pub palette: &'a Palette,
    pub tray: &'a [Shown],
    /// Indices into `tray` of the icons missing from the dock row.
    pub hidden: &'a [usize],
    pub(super) labels: &'a [(String, f32)],
    pub(super) tray_motion: &'a HashMap<Key, TrayMotion>,
    pub(super) tray_exits: &'a [TrayExit],
    pub hover: Option<usize>,
    pub(super) geometry: motion::FlyoutGeometry,
    pub(super) now: Instant,
}

fn centered_format(
    dw: &IDWriteFactory,
    family: PCWSTR,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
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
        format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(format)
    }
}

fn create_formats(dw: &IDWriteFactory, text: PCWSTR, display: PCWSTR, icons: PCWSTR, scale: f32) -> Result<Formats> {
    unsafe {
        let format = |family, weight, size| centered_format(dw, family, weight, size * scale);
        let tip = dw.CreateTextFormat(
            text,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            12.0,
            w!("en-us"),
        )?;
        tip.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        tip.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        tip.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        let row = dw.CreateTextFormat(
            text,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            11.5,
            w!("en-us"),
        )?;
        row.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        row.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        // One line per window: a long title ends in an ellipsis instead of
        // wrapping onto a second line the row has no room for.
        row.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let ellipsis = dw.CreateEllipsisTrimmingSign(&row)?;
        row.SetTrimming(
            &DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            },
            &ellipsis,
        )?;
        let thumb_row = dw.CreateTextFormat(
            text,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            11.5 * scale,
            w!("en-us"),
        )?;
        thumb_row.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        thumb_row.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        thumb_row.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        let ellipsis = dw.CreateEllipsisTrimmingSign(&thumb_row)?;
        thumb_row.SetTrimming(&trimming, &ellipsis)?;
        let line = |weight, size: f32, alignment| -> Result<IDWriteTextFormat> {
            let format = dw.CreateTextFormat(
                text,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )?;
            format.SetTextAlignment(alignment)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(format)
        };
        let trimmed = |weight, size: f32| -> Result<IDWriteTextFormat> {
            let format = centered_format(dw, text, weight, size * scale)?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let ellipsis = dw.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(&trimming, &ellipsis)?;
            Ok(format)
        };
        Ok(Formats {
            plugin_title: trimmed(DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.5)?,
            plugin_subtitle: trimmed(DWRITE_FONT_WEIGHT_NORMAL, 11.0)?,
            hover_title: line(DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            hover_title_trimmed: trimmed(DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0)?,
            hover_line: trimmed(DWRITE_FONT_WEIGHT_NORMAL, 11.5)?,
            hover_time: line(DWRITE_FONT_WEIGHT_NORMAL, 10.5, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            hover_time_right: line(DWRITE_FONT_WEIGHT_NORMAL, 10.5, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
            card_title: line(DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.5, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            card_head: line(DWRITE_FONT_WEIGHT_NORMAL, 10.0, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            card_right: line(DWRITE_FONT_WEIGHT_NORMAL, 11.5, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
            letter: format(display, DWRITE_FONT_WEIGHT_SEMI_BOLD, 15.0)?,
            time: format(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0)?,
            side_time: Default::default(),
            small: format(text, DWRITE_FONT_WEIGHT_NORMAL, 12.5)?,
            tray_label: Default::default(),
            value: format(text, DWRITE_FONT_WEIGHT_NORMAL, 11.0)?,
            search: format(icons, DWRITE_FONT_WEIGHT_NORMAL, 21.0)?,
            chevron: format(icons, DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
            glyph: format(icons, DWRITE_FONT_WEIGHT_NORMAL, 17.0)?,
            status_icon: format(icons, DWRITE_FONT_WEIGHT_NORMAL, 21.0)?,
            matrix: format(icons, DWRITE_FONT_WEIGHT_NORMAL, 14.0)?,
            badge: format(icons, DWRITE_FONT_WEIGHT_NORMAL, 8.0)?,
            badge_text: format(text, DWRITE_FONT_WEIGHT_NORMAL, 8.0)?,
            tip,
            row,
            thumb_row,
        })
    }
}

impl Frame<'_> {
    /// The lift level of an app slot, by its app ID. The whole apps group
    /// lifts together while the section is carried.
    fn lift_app(&self, id: &str) -> f32 {
        self.lift
            .filter(|(lift, _)| lift.lifts_app(id) || lift.lifts_section(logic::Section::Apps))
            .map_or(0.0, |(_, level)| level)
    }

    /// The lift level of a dock part, matched directly or by its section.
    fn lift_part(&self, part: logic::Part) -> f32 {
        self.lift
            .filter(|(lift, _)| lift.lifts_part(part))
            .map_or(0.0, |(_, level)| level)
    }

    /// The lift level of a part-less section, such as the launcher.
    fn lift_section(&self, section: logic::Section) -> f32 {
        self.lift
            .filter(|(lift, _)| lift.lifts_section(section))
            .map_or(0.0, |(_, level)| level)
    }

    /// Down a side, draws a compact part (the chevron or a tray icon) that
    /// runs `run` DIPs from `along`: its bottom-dock tile centre lands on the
    /// part's centre, `left` lands on `cross`.
    fn compact(&self, base: Matrix3x2, left: f32, along: f32, run: f32, cross: f32) -> Matrix3x2 {
        let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * self.layout_scale;
        Matrix3x2::translation(self.snap(cross - left), self.snap(along + run / 2.0 - middle)) * base
    }

    /// Places the drawing in its band down a side.
    fn band(&self, base: Matrix3x2, along: f32, cross: f32) -> Matrix3x2 {
        Matrix3x2::translation(self.snap(cross - along), self.snap(along)) * base
    }

    /// Rounds a DIP coordinate to the nearest physical pixel, for crisp edges.
    fn snap(&self, dip: f32) -> f32 {
        let scale = self.dpi as f32 / 96.0;
        (dip * scale).round() / scale
    }

    fn snap_rect(&self, left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
        rect(self.snap(left), self.snap(top), self.snap(right), self.snap(bottom))
    }

    /// One physical pixel, in DIPs.
    fn hairline(&self) -> f32 {
        96.0 / self.dpi as f32
    }
}

impl Renderer {
    pub fn new() -> Result<Self> {
        {
            let shared = Shared::get()?;
            let formats = shared.formats(1.0)?;
            Ok(Self {
                shared,
                formats,
                format_scale: 1.0,
                target: None,
                shared_target: None,
                percent_width: None,
            })
        }
    }

    /// Measure once per font scale; values and radio names never affect geometry.
    pub fn percent_width(&mut self, scale: f32) -> Result<f32> {
        self.update_formats(scale)?;
        if let Some(width) = self.percent_width {
            return Ok(width);
        }
        let wide: Vec<u16> = "100%".encode_utf16().collect();
        let width = unsafe {
            let layout = self
                .shared
                .dw
                .CreateTextLayout(&wide, &self.formats.small, 10000.0, 1000.0)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            (metrics.widthIncludingTrailingWhitespace / scale).ceil()
        };
        self.percent_width = Some(width);
        Ok(width)
    }

    pub fn prune_plugin_assets(&mut self, plugins: &crate::plugins::Host) {
        for target in self.target.iter_mut().chain(self.shared_target.iter_mut()) {
            target
                .art
                .retain(|key, (revision, _)| plugins.view(*key).is_some_and(|view| view.revision == *revision));
            target.plugin_icons.retain(|&(plugin, id, _), cached| {
                plugins
                    .icon(plugin, id)
                    .is_some_and(|bitmap| cached.source.as_ptr() == Arc::as_ptr(bitmap))
            });
            target
                .card_graphs
                .retain(|(key, _), cached| plugins.view(*key).is_some_and(|view| view.revision == cached.revision));
            target
                .compact_art
                .retain(|key, cached| plugins.view(*key).is_some_and(|view| view.revision == cached.revision));
        }
    }

    pub fn draw(&mut self, hwnd: HWND, frame: &Frame) -> Result<()> {
        self.update_formats(frame.layout_scale)?;
        self.ensure_side_time(frame)?;
        self.paint(hwnd, frame.dpi, frame.palette, |target, formats| {
            if let Some(leak) = frame.leak {
                unsafe { target.rt.Clear(Some(&frame.palette.background)) };
                light_leak(target, frame.edge, leak, frame.palette, 1.0);
                crate::theme::paint_rim_with(&target.rt, &target.brush, frame.palette, &mut target.rim);
            } else {
                background(target, frame.palette);
            }
            unsafe { draw(target, formats, frame) }.and_then(|()| draw_status(target, formats, frame))
        })
    }

    pub fn draw_on(&mut self, rt: &ID2D1HwndRenderTarget, frame: &Frame) -> Result<()> {
        self.update_formats(frame.layout_scale)?;
        self.ensure_side_time(frame)?;
        let target = shared_target(&mut self.shared_target, rt, frame.palette)?;
        unsafe { draw(target, &self.formats, frame) }.and_then(|()| draw_status(target, &self.formats, frame))
    }

    /// Lights the launcher's glass as it leaves or returns to the dock, so
    /// the dock's light fades with the morph instead of cutting out.
    pub fn light_on(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        edge: logic::Edge,
        leak: &crate::theme::Leak,
        palette: &Palette,
        opacity: f32,
    ) -> Result<()> {
        let target = shared_target(&mut self.shared_target, rt, palette)?;
        light_leak(target, edge, leak, palette, opacity);
        Ok(())
    }

    fn ensure_side_time(&self, frame: &Frame) -> Result<()> {
        if frame.edge.vertical() && self.formats.side_time.get().is_none() {
            let format = centered_format(
                &self.shared.dw,
                self.shared.text_font,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                12.0 * frame.layout_scale,
            )?;
            let _ = self.formats.side_time.set(format);
        }
        Ok(())
    }

    fn update_formats(&mut self, scale: f32) -> Result<()> {
        if self.format_scale != scale {
            self.formats = self.shared.formats(scale)?;
            self.format_scale = scale;
            self.percent_width = None;
        }
        Ok(())
    }

    pub fn draw_flyout(&mut self, hwnd: HWND, frame: &FlyoutFrame) -> Result<()> {
        let label = if frame.geometry.is_list() {
            Some(self.tray_label_format()?.clone())
        } else {
            None
        };
        self.paint(hwnd, frame.dpi, frame.palette, |target, _| {
            draw_flyout(target, frame, label.as_ref())
        })
    }

    pub fn draw_tip(&mut self, hwnd: HWND, dpi: u32, palette: &Palette, tip: &str) -> Result<()> {
        self.paint(hwnd, dpi, palette, |target, formats| {
            background(target, palette);
            let size = unsafe { target.rt.GetSize() };
            unsafe { target.brush.SetColor(&palette.text) };
            text(
                &target.rt,
                &target.brush,
                &formats.tip,
                tip,
                rect(TIP_PAD.0, TIP_PAD.1, size.width - TIP_PAD.0, size.height),
            );
            Ok(())
        })
    }

    fn tray_label_format(&self) -> Result<&IDWriteTextFormat> {
        if let Some(format) = self.formats.tray_label.get() {
            return Ok(format);
        }
        unsafe {
            let dw = &self.shared.dw;
            let format = centered_format(dw, self.shared.text_font, DWRITE_FONT_WEIGHT_NORMAL, 13.0)?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let ellipsis = dw.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &ellipsis,
            )?;
            Ok(self.formats.tray_label.get_or_init(|| format))
        }
    }

    pub(super) fn measure_tray_label(&self, label: &str) -> Result<f32> {
        let format = self.tray_label_format()?;
        with_utf16(label, |wide| unsafe {
            let layout = self
                .shared
                .dw
                .CreateTextLayout(wide, format, 16_384.0, motion::LIST_ROW)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok(metrics.width.ceil())
        })
    }

    /// A tooltip's window size in DIPs, wrapping past `max` DIPs of text.
    pub fn measure_tip(&self, tip: &str, max: f32) -> Result<(f32, f32)> {
        let wide: Vec<u16> = tip.encode_utf16().collect();
        unsafe {
            let layout = self.shared.dw.CreateTextLayout(&wide, &self.formats.tip, max, 1000.0)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok((
                metrics.widthIncludingTrailingWhitespace.ceil() + 2.0 * TIP_PAD.0,
                metrics.height.ceil() + 2.0 * TIP_PAD.1,
            ))
        }
    }

    /// The clock card's window size in DIPs.
    pub fn measure_card(card: &Card) -> (f32, f32) {
        let rows = card.days.len().div_ceil(7) as f32;
        let mut height = CARD_PAD + CARD_TITLE + CARD_GAP + CARD_HEAD + rows * CARD_CELL.1;
        let lines = card.zones.len();
        if lines > 0 {
            height += 2.0 * CARD_RULE_GAP - 2.0 + lines as f32 * CARD_LINE;
        }
        (7.0 * CARD_CELL.0 + 2.0 * CARD_PAD, height + CARD_PAD - 2.0)
    }

    pub fn draw_card(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        palette: &Palette,
        card: &Card,
        hover: Option<usize>,
    ) -> Result<()> {
        self.paint(hwnd, dpi, palette, |target, formats| {
            background(target, palette);
            let size = unsafe { target.rt.GetSize() };
            let (rt, brush) = (&target.rt, &target.brush);
            let (left, right) = (CARD_PAD, size.width - CARD_PAD);
            let mut y = CARD_PAD;
            unsafe {
                brush.SetColor(&palette.text);
                text(
                    rt,
                    brush,
                    &formats.card_title,
                    &card.title,
                    rect(left, y, right, y + CARD_TITLE),
                );
                brush.SetColor(&palette.subtext);
                text(
                    rt,
                    brush,
                    &formats.card_right,
                    &card.week,
                    rect(left, y, right, y + CARD_TITLE),
                );
                y += CARD_TITLE + CARD_GAP;
                for (column, name) in card.weekdays.iter().enumerate() {
                    let x = left + column as f32 * CARD_CELL.0;
                    text(
                        rt,
                        brush,
                        &formats.card_head,
                        name,
                        rect(x, y, x + CARD_CELL.0, y + CARD_HEAD),
                    );
                }
                y += CARD_HEAD;
                for (index, day) in card.days.iter().enumerate() {
                    let x = left + (index % 7) as f32 * CARD_CELL.0;
                    let top = y + (index / 7) as f32 * CARD_CELL.1;
                    let cell = rect(x, top, x + CARD_CELL.0, top + CARD_CELL.1);
                    if hover == Some(index) {
                        brush.SetColor(&palette.row_selected);
                        rt.FillRoundedRectangle(&rounded(cell, 6.0), brush);
                    }
                    let color = if day.today {
                        brush.SetColor(&palette.accent);
                        rt.FillRoundedRectangle(
                            &rounded(
                                rect(cell.left + 2.0, cell.top + 2.0, cell.right - 2.0, cell.bottom - 2.0),
                                6.0,
                            ),
                            brush,
                        );
                        palette.background_solid
                    } else if day.current {
                        palette.text
                    } else {
                        D2D1_COLOR_F { a: 0.3, ..palette.text }
                    };
                    brush.SetColor(&color);
                    text(rt, brush, &formats.value, &day.day.to_string(), cell);
                }
                y += card.days.len().div_ceil(7) as f32 * CARD_CELL.1;
                let lines: Vec<(&str, String)> = card
                    .zones
                    .iter()
                    .map(|(city, time, offset)| (city.as_str(), format!("{time}  {offset}")))
                    .collect();
                if !lines.is_empty() {
                    y += CARD_RULE_GAP;
                    brush.SetColor(&palette.divider);
                    rt.FillRectangle(&rect(left, y, right, y + 96.0 / dpi as f32), brush);
                    y += CARD_RULE_GAP - 2.0;
                    for (name, value) in lines {
                        let line = rect(left, y, right, y + CARD_LINE);
                        brush.SetColor(&palette.subtext);
                        text(rt, brush, &formats.row, name, line);
                        brush.SetColor(&palette.text);
                        text(rt, brush, &formats.card_right, &value, line);
                        y += CARD_LINE;
                    }
                }
            }
            Ok(())
        })
    }

    // --- Plugin hover cards and badges -------------------------------------

    /// Measures a plugin's hover card. Runs once per update, not per frame.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn layout_hover(
        &self,
        key: crate::plugins::SectionKey,
        revision: crate::plugins::Revision,
        updated: Instant,
        shown: Instant,
        art: bool,
        card: &wisp_plugin_api::HoverCard,
    ) -> Result<HoverLayout> {
        use wisp_plugin_api::HoverRow;
        let formats = &self.formats;
        let text_width = if art {
            HOVER_WIDTH - HOVER_HEADER_ART - HOVER_HEADER_GAP
        } else {
            HOVER_WIDTH
        };
        let title_text = card.title.as_str().to_owned();
        let title_scroll = self.layout(&formats.hover_title, &title_text, HOVER_TITLE_MAX, HOVER_TITLE_H)?;
        let title_span = unsafe {
            let mut metrics = DWRITE_TEXT_METRICS::default();
            title_scroll.GetMetrics(&mut metrics)?;
            metrics.widthIncludingTrailingWhitespace
        };
        let title = self.layout(&formats.hover_title_trimmed, &title_text, text_width, HOVER_TITLE_H)?;
        let overflow = title_span > text_width + 0.5;
        let mut header_lines = Vec::new();
        let mut rows = Vec::with_capacity(card.rows().len());
        let mut row_height = 0.0;
        let mut rows_iter = card.rows().peekable();
        while matches!(rows_iter.peek(), Some(HoverRow::Line { .. })) {
            let Some(HoverRow::Line { text }) = rows_iter.next() else {
                break;
            };
            header_lines.push(self.layout(&formats.hover_line, text.as_str(), text_width, HOVER_LINE_H)?);
        }
        for row in rows_iter {
            rows.push(match row {
                HoverRow::Line { text } => {
                    row_height += HOVER_LINE_ROW;
                    let text = self.layout(&formats.hover_line, text.as_str(), HOVER_WIDTH, HOVER_LINE_ROW)?;
                    HoverRowLayout::Line { text }
                }
                HoverRow::Text { label, value } => {
                    row_height += HOVER_ROW;
                    let value = self.layout(&formats.plugin_subtitle, value.as_str(), HOVER_WIDTH, HOVER_ROW)?;
                    unsafe { value.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)? };
                    // The label takes whatever the value leaves, and never
                    // less than half the row.
                    let mut metrics = DWRITE_TEXT_METRICS::default();
                    unsafe { value.GetMetrics(&mut metrics)? };
                    let room = (HOVER_WIDTH - metrics.width.ceil() - 2.0 * HOVER_GAP).max(HOVER_WIDTH * 0.5);
                    let label = self.layout(&formats.plugin_subtitle, label.as_str(), room, HOVER_ROW)?;
                    HoverRowLayout::Text { label, value }
                }
                HoverRow::IconText { icon, text } => {
                    row_height += HOVER_ROW;
                    let text = self.layout(
                        &formats.plugin_subtitle,
                        text.as_str(),
                        HOVER_WIDTH - HOVER_ICON - HOVER_GAP,
                        HOVER_ROW,
                    )?;
                    HoverRowLayout::IconText {
                        icon: icon.clone(),
                        text,
                    }
                }
                HoverRow::Progress { label, fraction } => {
                    row_height += HOVER_PROGRESS;
                    let label = self.layout(&formats.plugin_subtitle, label.as_str(), HOVER_WIDTH, 14.0)?;
                    HoverRowLayout::Progress {
                        label,
                        fraction: *fraction,
                    }
                }
                HoverRow::Graph { label, value, graph } => {
                    row_height += HOVER_GRAPH;
                    let label = self.layout(&formats.plugin_subtitle, label.as_str(), HOVER_WIDTH * 0.55, 14.0)?;
                    let value = self.layout(&formats.plugin_subtitle, value.as_str(), HOVER_WIDTH, 14.0)?;
                    unsafe { value.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)? };
                    let (line, area) = graph_geometry(
                        &self.shared.factory,
                        graph,
                        rect(0.0, 0.0, HOVER_WIDTH, HOVER_GRAPH_PLOT),
                    )?;
                    HoverRowLayout::Graph {
                        label,
                        value,
                        line,
                        area,
                    }
                }
                HoverRow::Timeline {
                    position_ms,
                    duration_ms,
                    playing,
                } => {
                    row_height += HOVER_TIMELINE_ROW;
                    let duration_ms = (*duration_ms).max(1);
                    HoverRowLayout::Timeline {
                        position_ms: (*position_ms).min(duration_ms),
                        duration_ms,
                        playing: *playing,
                    }
                }
            });
        }
        let text_block = HOVER_TITLE_H + header_lines.len() as f32 * HOVER_LINE_H;
        let header_height = if art {
            HOVER_HEADER_ART.max(text_block)
        } else {
            text_block
        };
        let gap = if rows.is_empty() { 0.0 } else { HOVER_SECTION_GAP };
        Ok(HoverLayout {
            key,
            revision,
            updated,
            shown,
            art,
            title_text,
            title,
            title_scroll,
            title_span,
            text_width,
            overflow,
            header_lines,
            rows,
            size: (
                HOVER_WIDTH + 2.0 * CARD_PAD,
                CARD_PAD + header_height + gap + row_height + CARD_PAD,
            ),
        })
    }

    fn layout(&self, format: &IDWriteTextFormat, text: &str, width: f32, height: f32) -> Result<IDWriteTextLayout> {
        with_utf16(text, |wide| unsafe {
            self.shared.dw.CreateTextLayout(wide, format, width, height)
        })
    }

    /// Draws a measured hover card. `plugins` resolves its art and icons.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_hover(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        palette: &Palette,
        card: &HoverLayout,
        plugins: &crate::plugins::Host,
        icons: &HashMap<String, Arc<IconPixels>>,
        now: Instant,
        animations_enabled: bool,
    ) -> Result<()> {
        self.paint(hwnd, dpi, palette, |target, formats| {
            background(target, palette);
            let left = CARD_PAD;
            let right = left + HOVER_WIDTH;
            let text_x = if card.art {
                left + HOVER_HEADER_ART + HOVER_HEADER_GAP
            } else {
                left
            };
            let text_width = if card.art {
                HOVER_WIDTH - HOVER_HEADER_ART - HOVER_HEADER_GAP
            } else {
                HOVER_WIDTH
            };
            let text_block = HOVER_TITLE_H + card.header_lines.len() as f32 * HOVER_LINE_H;
            let header_height = if card.art {
                HOVER_HEADER_ART.max(text_block)
            } else {
                text_block
            };
            if card.art {
                let art_rect = rect(left, CARD_PAD, left + HOVER_HEADER_ART, CARD_PAD + HOVER_HEADER_ART);
                let corner = rounded(art_rect, 6.0);
                if let Some(view) = plugins.view(card.key) {
                    if let Some(art) = view.body.card.as_ref().and_then(|body| body.art.as_ref()) {
                        let brush = art_brush(target, card.key, view.revision, art)?.clone();
                        let zoom = HOVER_HEADER_ART / art.side() as f32;
                        unsafe {
                            brush
                                .SetTransform(&(Matrix3x2::scale(zoom, zoom) * Matrix3x2::translation(left, CARD_PAD)));
                            target.rt.FillRoundedRectangle(&corner, &brush);
                        }
                    } else if card.revision == view.revision {
                        unsafe {
                            target.brush.SetColor(&D2D1_COLOR_F {
                                a: 0.08,
                                ..palette.text
                            });
                            target.rt.FillRoundedRectangle(&corner, &target.brush);
                        }
                    }
                }
            }
            let title_y = CARD_PAD + (header_height - text_block) / 2.0;
            unsafe { target.brush.SetColor(&palette.text) };
            if animations_enabled && card.overflow {
                let offset = marquee_offset(crate::motion::since(card.shown, now), card.marquee_span());
                let clip = rect(text_x, title_y, text_x + text_width, title_y + HOVER_TITLE_H);
                // The title fades out at an edge it has more text beyond.
                let fade = marquee_fade(target, text_x, text_width, offset, card.marquee_span());
                unsafe {
                    match &fade {
                        Some(mask) => target.rt.PushLayer(
                            &D2D1_LAYER_PARAMETERS {
                                contentBounds: clip,
                                opacity: 1.0,
                                opacityBrush: std::mem::ManuallyDrop::new(Some(mask.clone().into())),
                                maskTransform: Matrix3x2::identity(),
                                ..Default::default()
                            },
                            None,
                        ),
                        None => target.rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED),
                    }
                    draw_layout(target, &card.title_scroll, text_x - offset, title_y);
                    match fade {
                        Some(_) => target.rt.PopLayer(),
                        None => target.rt.PopAxisAlignedClip(),
                    }
                }
            } else {
                draw_layout(target, &card.title, text_x, title_y);
            }
            let mut line_y = title_y + HOVER_TITLE_H;
            unsafe { target.brush.SetColor(&palette.subtext) };
            for line in &card.header_lines {
                draw_layout(target, line, text_x, line_y);
                line_y += HOVER_LINE_H;
            }
            let mut y = CARD_PAD + header_height + if card.rows.is_empty() { 0.0 } else { HOVER_SECTION_GAP };
            for row in &card.rows {
                match row {
                    HoverRowLayout::Line { text } => {
                        unsafe { target.brush.SetColor(&palette.subtext) };
                        draw_layout(target, text, left, y);
                    }
                    HoverRowLayout::Text { label, value } => {
                        unsafe { target.brush.SetColor(&palette.text) };
                        draw_layout(target, label, left, y);
                        unsafe { target.brush.SetColor(&palette.subtext) };
                        draw_layout(target, value, left, y);
                    }
                    HoverRowLayout::IconText { icon, text } => {
                        let top = y + (HOVER_ROW - HOVER_ICON) / 2.0;
                        draw_hover_icon(
                            target,
                            formats,
                            palette,
                            plugins,
                            icons,
                            card.key,
                            icon,
                            rect(left, top, left + HOVER_ICON, top + HOVER_ICON),
                        )?;
                        unsafe { target.brush.SetColor(&palette.text) };
                        draw_layout(target, text, left + HOVER_ICON + HOVER_GAP, y);
                    }
                    HoverRowLayout::Progress { label, fraction } => {
                        unsafe { target.brush.SetColor(&palette.text) };
                        draw_layout(target, label, left, y);
                        let top = y + 15.0;
                        let bar = |end: f32| rounded(rect(left, top, end, top + 5.0), 2.5);
                        unsafe {
                            target.brush.SetColor(&palette.divider);
                            target.rt.FillRoundedRectangle(&bar(right), &target.brush);
                            if *fraction > 0 {
                                target.brush.SetColor(&palette.accent);
                                let filled = left
                                    + (right - left) * f32::from(*fraction)
                                        / f32::from(wisp_plugin_api::PROGRESS_STEPS);
                                target.rt.FillRoundedRectangle(&bar(filled), &target.brush);
                            }
                        }
                    }
                    HoverRowLayout::Graph {
                        label,
                        value,
                        line,
                        area,
                    } => {
                        unsafe { target.brush.SetColor(&palette.text) };
                        draw_layout(target, label, left, y);
                        unsafe { target.brush.SetColor(&palette.subtext) };
                        draw_layout(target, value, left, y);
                        unsafe {
                            target
                                .rt
                                .SetTransform(&Matrix3x2::translation(left, y + HOVER_GRAPH_TOP));
                        }
                        draw_graph(target, palette, line, area, dpi as f32 / 96.0, 0.16, 0.9);
                        unsafe { target.rt.SetTransform(&Matrix3x2::identity()) };
                    }
                    HoverRowLayout::Timeline {
                        position_ms,
                        duration_ms,
                        playing,
                    } => {
                        let elapsed = crate::motion::since(card.updated, now);
                        let position = timeline_position(*position_ms, *duration_ms, *playing, elapsed);
                        draw_hover_timeline(
                            target,
                            formats,
                            palette,
                            (left, right),
                            y,
                            position,
                            *duration_ms,
                            dpi as f32 / 96.0,
                        );
                    }
                }
                y += match row {
                    HoverRowLayout::Line { .. } => HOVER_LINE_ROW,
                    HoverRowLayout::Progress { .. } => HOVER_PROGRESS,
                    HoverRowLayout::Graph { .. } => HOVER_GRAPH,
                    HoverRowLayout::Timeline { .. } => HOVER_TIMELINE_ROW,
                    _ => HOVER_ROW,
                };
            }
            Ok(())
        })
    }

    // -----------------------------------------------------------------------

    /// Paints the tile chrome beneath the popup's DWM thumbnails.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_windows(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        palette: &Palette,
        rows: &[String],
        hover: Option<usize>,
        close_hover: Option<usize>,
        style: WindowRows<'_>,
        targets: &[isize],
        icon: Option<&Arc<IconPixels>>,
        attention: &logic::AttentionTracker,
    ) -> Result<()> {
        self.paint(hwnd, dpi, palette, |target, formats| {
            background(target, palette);
            let size = unsafe { target.rt.GetSize() };
            let (previews, list, closable) = match style {
                WindowRows::Previews { thumbnails, closable } => {
                    (Some(thumbnails), logic::ListGrid::default(), closable)
                }
                WindowRows::Titles(list) => (None, list, false),
            };
            // Columns share the width; one column fills it, as before.
            let column = (size.width - 2.0 * logic::LIST_PAD.0) / list.columns.max(1) as f32;
            let foreground = unsafe { GetForegroundWindow() }.0 as isize;
            let has_attention = !attention.is_empty();
            let root_foreground = if has_attention {
                crate::commands::open_windows::root_owner(foreground)
            } else {
                0
            };
            for (index, row) in rows.iter().enumerate() {
                let (mut line, highlight) = if let Some(p) = previews {
                    let [left, top, right, bottom] = logic::thumbnail_rect(&p.grid, index, dpi as f32 / 96.0);
                    let trailing = if closable {
                        logic::THUMB_TITLE_H
                    } else {
                        logic::THUMB_INSET
                    };
                    (
                        rect(
                            left + logic::THUMB_TEXT_OFFSET,
                            top,
                            right - trailing,
                            top + logic::THUMB_TITLE_H,
                        ),
                        rect(left, top, right, bottom),
                    )
                } else {
                    let (col, row) = list.cell(index);
                    let top = logic::LIST_PAD.1 + row as f32 * logic::LIST_ROW;
                    let left = logic::LIST_PAD.0 + col as f32 * column;
                    let line = rect(left, top, left + column, top + logic::LIST_ROW);
                    (line, line)
                };
                let row_hwnd = targets.get(index).copied();
                let is_active = row_hwnd == Some(foreground) && foreground != 0;
                let needs_attention = has_attention
                    && !is_active
                    && row_hwnd.is_some_and(|h| h != root_foreground && attention.contains(h));
                let radius = if previews.is_some() {
                    TILE_RADIUS
                } else {
                    logic::LIST_RADIUS
                };
                if needs_attention {
                    let fill = attention_tile_color(palette, 0.0, 1.0);
                    unsafe {
                        target.brush.SetColor(&fill);
                        target
                            .rt
                            .FillRoundedRectangle(&rounded(highlight, radius), &target.brush);
                    }
                }
                if hover == Some(index) || (previews.is_some() && is_active) {
                    let mut color = palette.row_selected;
                    if hover != Some(index) {
                        color.a *= logic::THUMB_ACTIVE_ALPHA;
                    }
                    unsafe {
                        target.brush.SetColor(&color);
                        target
                            .rt
                            .FillRoundedRectangle(&rounded(highlight, radius), &target.brush);
                    }
                }
                if let Some(p) = previews {
                    if index < targets.len() {
                        if let Some(pixels) = icon {
                            let bitmap = app_bitmap(target, "window-list-icon", pixels)?;
                            let scale = dpi as f32 / 96.0;
                            let left = highlight.left + logic::THUMB_INSET;
                            let top = highlight.top + (logic::THUMB_TITLE_H - logic::THUMB_ICON) / 2.0;
                            unsafe {
                                target.rt.DrawBitmap(
                                    &bitmap,
                                    Some(&rect(left, top, left + logic::THUMB_ICON, top + logic::THUMB_ICON)),
                                    1.0,
                                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                    None,
                                );
                            }
                            if p.fallback(index) {
                                // Never enlarge a small source bitmap, including at fractional DPI.
                                let icon_size = (logic::THUMB_FALLBACK_ICON * scale)
                                    .round()
                                    .min(pixels.width.min(pixels.height) as f32)
                                    / scale;
                                let [left, top, right, bottom] = logic::thumbnail_preview_rect(&p.grid, index, scale);
                                let x = (((left + right - icon_size) / 2.0) * scale).round() / scale;
                                let y = (((top + bottom - icon_size) / 2.0) * scale).round() / scale;
                                unsafe {
                                    target.rt.DrawBitmap(
                                        &bitmap,
                                        Some(&rect(x, y, x + icon_size, y + icon_size)),
                                        1.0,
                                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                        None,
                                    );
                                }
                            }
                        }
                        if closable && hover == Some(index) {
                            let [left, top, right, bottom] =
                                logic::thumbnail_close_rect(&p.grid, index, dpi as f32 / 96.0);
                            if close_hover == Some(index) {
                                let inset = logic::THUMB_CLOSE_INSET;
                                unsafe {
                                    target.brush.SetColor(&palette.row_selected);
                                    target.rt.FillRoundedRectangle(
                                        &rounded(
                                            rect(left + inset, top + inset, right - inset, bottom - inset),
                                            TILE_RADIUS,
                                        ),
                                        &target.brush,
                                    );
                                }
                            }
                            unsafe {
                                target.brush.SetColor(&palette.text);
                            }
                            let x = (left + right) / 2.0;
                            let y = (top + bottom) / 2.0;
                            let half = logic::THUMB_CLOSE_GLYPH;
                            unsafe {
                                target.rt.DrawLine(
                                    windows_numerics::Vector2 {
                                        X: x - half,
                                        Y: y - half,
                                    },
                                    windows_numerics::Vector2 {
                                        X: x + half,
                                        Y: y + half,
                                    },
                                    &target.brush,
                                    1.0,
                                    None,
                                );
                                target.rt.DrawLine(
                                    windows_numerics::Vector2 {
                                        X: x + half,
                                        Y: y - half,
                                    },
                                    windows_numerics::Vector2 {
                                        X: x - half,
                                        Y: y + half,
                                    },
                                    &target.brush,
                                    1.0,
                                    None,
                                );
                            }
                        }
                    } else {
                        // "+N more" lines up with the titles beside it.
                        line.left = highlight.left + logic::THUMB_MORE_TEXT_INSET;
                        line.right = highlight.right - logic::THUMB_INSET;
                    }
                }
                unsafe {
                    let color = if previews.is_some() && hover != Some(index) && !is_active && !needs_attention {
                        D2D1_COLOR_F {
                            a: palette.text.a * logic::THUMB_MUTED_ALPHA,
                            ..palette.text
                        }
                    } else {
                        palette.text
                    };
                    target.brush.SetColor(&color);
                }
                // Previews place titles with their own offsets; only the text list pads.
                let text = if previews.is_some() {
                    line
                } else {
                    rect(
                        line.left + logic::LIST_TEXT_PAD,
                        line.top,
                        line.right - logic::LIST_TEXT_PAD,
                        line.bottom,
                    )
                };
                with_utf16(row, |wide| unsafe {
                    target.rt.DrawText(
                        wide,
                        if previews.is_some() {
                            &formats.thumb_row
                        } else {
                            &formats.row
                        },
                        &text,
                        &target.brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                });
            }
            Ok(())
        })
    }

    /// The window list's size in DIPs as one column: its width fits the
    /// widest title.
    pub fn measure_windows(&self, rows: &[String]) -> Result<(f32, f32)> {
        let mut width = 0.0f32;
        for row in rows {
            let wide: Vec<u16> = row.encode_utf16().collect();
            unsafe {
                let layout = self
                    .shared
                    .dw
                    .CreateTextLayout(&wide, &self.formats.row, logic::LIST_TEXT_MAX, 1000.0)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics)?;
                width = width.max(metrics.widthIncludingTrailingWhitespace);
            }
        }
        Ok((
            width.ceil().min(logic::LIST_TEXT_MAX) + 2.0 * (logic::LIST_PAD.0 + logic::LIST_TEXT_PAD),
            rows.len() as f32 * logic::LIST_ROW + 2.0 * logic::LIST_PAD.1,
        ))
    }

    /// Draws the desktop pill: a dot per desktop, the current one long, then its name.
    pub fn draw_desktops(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        palette: &Palette,
        (current, count): (usize, usize),
        name: &str,
    ) -> Result<()> {
        self.paint(hwnd, dpi, palette, |target, formats| {
            background(target, palette);
            let size = unsafe { target.rt.GetSize() };
            let middle = size.height / 2.0;
            let mut x = DESKTOP_PAD;
            for index in 0..count {
                let (width, color) = if index == current {
                    (DESKTOP_DOT_CURRENT, palette.text)
                } else {
                    (
                        DESKTOP_DOT,
                        D2D1_COLOR_F {
                            a: 0.35,
                            ..palette.text
                        },
                    )
                };
                unsafe {
                    target.brush.SetColor(&color);
                    target.rt.FillRoundedRectangle(
                        &rounded(
                            rect(x, middle - DESKTOP_DOT / 2.0, x + width, middle + DESKTOP_DOT / 2.0),
                            DESKTOP_DOT / 2.0,
                        ),
                        &target.brush,
                    );
                }
                x += width + DESKTOP_GAP;
            }
            unsafe { target.brush.SetColor(&palette.text) };
            let left = x - DESKTOP_GAP + DESKTOP_LABEL_GAP;
            text(
                &target.rt,
                &target.brush,
                &formats.tip,
                name,
                rect(left, TIP_PAD.1, size.width, size.height),
            );
            Ok(())
        })
    }

    /// The desktop pill's window size in DIPs.
    pub fn measure_desktops(&self, count: usize, name: &str) -> Result<(f32, f32)> {
        let (label, height) = self.measure_tip(name, 1000.0)?;
        let dots = count as f32 * (DESKTOP_DOT + DESKTOP_GAP) - DESKTOP_GAP + DESKTOP_DOT_CURRENT - DESKTOP_DOT;
        let label = label - 2.0 * TIP_PAD.0;
        Ok((2.0 * DESKTOP_PAD + dots + DESKTOP_LABEL_GAP + label, height))
    }

    /// Sizes the target to the window, then draws with `f` between BeginDraw and EndDraw.
    fn paint(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        palette: &Palette,
        f: impl FnOnce(&mut Target, &Formats) -> Result<()>,
    ) -> Result<()> {
        unsafe {
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client)?;
            let size = D2D_SIZE_U {
                width: client.right.max(1) as u32,
                height: client.bottom.max(1) as u32,
            };
            if self.target.is_none() {
                crate::util::perf::event("dock_target_create");
                crate::flicker_log::note(
                    crate::flicker_log::Event::TargetMade,
                    [crate::flicker_log::DOCK, size.width as i32, size.height as i32, 0, 0],
                );
                let rt = self.shared.factory.CreateHwndRenderTarget(
                    &D2D1_RENDER_TARGET_PROPERTIES {
                        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        ..Default::default()
                    },
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd,
                        pixelSize: size,
                        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                    },
                )?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                self.target = Some(Target {
                    brush: rt.CreateSolidColorBrush(&palette.text, None)?,
                    factory: self.shared.factory.clone(),
                    rt,
                    rim: crate::theme::Rim::default(),
                    leak: None,
                    bitmaps: HashMap::new(),
                    shield_bitmap: None,
                    tray: HashMap::new(),
                    art: HashMap::new(),
                    plugin_icons: HashMap::new(),
                    card_graphs: HashMap::new(),
                    compact_art: HashMap::new(),
                    app_ids: AppIds::default(),
                    size,
                });
            }
            let target = self.target.as_mut().unwrap();
            if target.size.width != size.width || target.size.height != size.height {
                target.rt.Resize(&size)?;
                target.size = size;
            }
            target.rt.SetDpi(dpi as f32, dpi as f32);
            target.rt.BeginDraw();
            let drawn = f(target, &self.formats);
            let mut tag = 0;
            let ended = target.rt.EndDraw(Some(&mut tag), None).inspect_err(|error| {
                if error.code() != D2DERR_RECREATE_TARGET {
                    crate::draw_guard::failed(tag, error);
                }
            });
            let result = drawn.and(ended);
            if result.as_ref().is_err_and(|e| e.code() == D2DERR_RECREATE_TARGET) {
                crate::flicker_log::note(
                    crate::flicker_log::Event::TargetLost,
                    [crate::flicker_log::DOCK, 0, 0, 0, 0],
                );
                self.target = None;
                return Ok(());
            }
            result
        }
    }
}

/// A tooltip's text inset, in DIPs.
pub(super) const TIP_PAD: (f32, f32) = (8.0, 5.0);
/// The clock card: its padding, title row, gap, weekday row, day cells
/// (width, height), the space either side of its rule, and a zone's line.
const CARD_PAD: f32 = 12.0;
const CARD_TITLE: f32 = 20.0;
const CARD_GAP: f32 = 4.0;
const CARD_HEAD: f32 = 18.0;
const CARD_CELL: (f32, f32) = (28.0, 24.0);
const CARD_RULE_GAP: f32 = 8.0;
const CARD_LINE: f32 = 20.0;

pub(super) fn card_day_at(x: f32, y: f32, days: usize) -> Option<usize> {
    let x = x - CARD_PAD;
    let y = y - (CARD_PAD + CARD_TITLE + CARD_GAP + CARD_HEAD);
    if !(0.0..7.0 * CARD_CELL.0).contains(&x) || y < 0.0 {
        return None;
    }
    let index = (y / CARD_CELL.1) as usize * 7 + (x / CARD_CELL.0) as usize;
    (index < days).then_some(index)
}

#[test]
fn calendar_hover_excludes_headers_padding_and_zone_rows() {
    let top = CARD_PAD + CARD_TITLE + CARD_GAP + CARD_HEAD;
    for days in [28, 35, 42] {
        for i in 0..days {
            let x = CARD_PAD + (i % 7) as f32 * CARD_CELL.0;
            let y = top + (i / 7) as f32 * CARD_CELL.1;
            assert_eq!(card_day_at(x, y, days), Some(i));
            assert_eq!(card_day_at(x + CARD_CELL.0 - 0.1, y + CARD_CELL.1 - 0.1, days), Some(i));
        }
        assert_eq!(card_day_at(CARD_PAD, top - 1.0, days), None);
        assert_eq!(card_day_at(CARD_PAD - 1.0, top, days), None);
        assert_eq!(card_day_at(CARD_PAD + 7.0 * CARD_CELL.0, top, days), None);
        assert_eq!(card_day_at(CARD_PAD, top + (days / 7) as f32 * CARD_CELL.1, days), None);
    }
}

// --- Plugin hover cards and badges -----------------------------------------

/// A plugin section's hover card, measured once when it appears.
pub(super) struct HoverLayout {
    key: crate::plugins::SectionKey,
    revision: crate::plugins::Revision,
    /// When the view this card describes arrived, for advancing its timeline.
    updated: Instant,
    /// When this card first showed, for its title's marquee.
    shown: Instant,
    art: bool,
    title_text: String,
    title: IDWriteTextLayout,
    title_scroll: IDWriteTextLayout,
    title_span: f32,
    text_width: f32,
    overflow: bool,
    header_lines: Vec<IDWriteTextLayout>,
    rows: Vec<HoverRowLayout>,
    pub size: (f32, f32),
}

impl HoverLayout {
    /// The start time of a marquee that carries on across a view refresh.
    pub(super) fn continues(&self, key: crate::plugins::SectionKey, title: &str) -> Option<Instant> {
        (self.key == key && self.title_text == title).then_some(self.shown)
    }

    pub(super) fn shown(&self) -> Instant {
        self.shown
    }

    fn marquee_span(&self) -> f32 {
        (self.title_span - self.text_width).max(0.0)
    }

    fn timeline_running(&self, now: Instant) -> bool {
        let elapsed = crate::motion::since(self.updated, now);
        self.rows.iter().any(|row| match row {
            HoverRowLayout::Timeline {
                position_ms,
                duration_ms,
                playing: true,
            } => timeline_position(*position_ms, *duration_ms, true, elapsed) < *duration_ms,
            _ => false,
        })
    }

    /// Whether a timer is needed to keep this card current.
    pub(super) fn animating(&self, animations_enabled: bool, now: Instant) -> bool {
        (animations_enabled && self.overflow) || self.timeline_running(now)
    }

    /// Whether the next animation tick changes anything on screen.
    pub(super) fn should_redraw(&self, animations_enabled: bool, now: Instant) -> bool {
        let marquee = animations_enabled
            && self.overflow
            && marquee_moving(crate::motion::since(self.shown, now), self.marquee_span());
        let timeline = self.timeline_running(now);
        marquee || timeline
    }
}

#[allow(clippy::large_enum_variant)] // Rows keep their layouts inline, like the protocol's rows.
enum HoverRowLayout {
    Line {
        text: IDWriteTextLayout,
    },
    Text {
        label: IDWriteTextLayout,
        value: IDWriteTextLayout,
    },
    IconText {
        icon: wisp_plugin_api::Icon,
        text: IDWriteTextLayout,
    },
    Progress {
        label: IDWriteTextLayout,
        fraction: u16,
    },
    Graph {
        label: IDWriteTextLayout,
        value: IDWriteTextLayout,
        line: ID2D1PathGeometry,
        area: ID2D1PathGeometry,
    },
    Timeline {
        position_ms: u32,
        duration_ms: u32,
        playing: bool,
    },
}
/// A hover card's content width, row heights, icon size and gap, in DIPs.
const HOVER_WIDTH: f32 = 248.0;
const HOVER_ROW: f32 = 20.0;
const HOVER_LINE_ROW: f32 = 18.0;
const HOVER_PROGRESS: f32 = 26.0;
const HOVER_GRAPH: f32 = 42.0;
const HOVER_GRAPH_TOP: f32 = 17.0;
const HOVER_GRAPH_PLOT: f32 = 20.0;
const HOVER_TIMELINE_ROW: f32 = 30.0;
const HOVER_ICON: f32 = 14.0;
const HOVER_GAP: f32 = 6.0;
const HOVER_ART: f32 = 56.0;
const HOVER_HEADER_ART: f32 = HOVER_ART;
const HOVER_HEADER_GAP: f32 = 12.0;
const HOVER_TITLE_H: f32 = 18.0;
const HOVER_LINE_H: f32 = 15.0;
const HOVER_SECTION_GAP: f32 = 10.0;
const HOVER_TITLE_MAX: f32 = 16_384.0;
const HOVER_TIMELINE_TRACK: f32 = 5.0;
const HOVER_TIMELINE_KNOB: f32 = 4.0;
const HOVER_TIMELINE_TRACK_Y: f32 = 6.0;
const HOVER_TIMELINE_TIME_Y: f32 = 15.0;
const HOVER_TIMELINE_TIME_H: f32 = 14.0;
/// How far a marquee title fades out at an edge, in DIPs.
const MARQUEE_FADE: f32 = 16.0;

/// A horizontal mask over a marquee title of `width` at `x`: opaque, except
/// where an edge has more title beyond it.
fn marquee_fade(target: &Target, x: f32, width: f32, offset: f32, span: f32) -> Option<ID2D1LinearGradientBrush> {
    let edge = (MARQUEE_FADE / width).min(0.5);
    let left = if offset > 0.5 { 0.0 } else { 1.0 };
    let right = if offset < span - 0.5 { 0.0 } else { 1.0 };
    let stop = |position, a| D2D1_GRADIENT_STOP {
        position,
        color: D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a,
        },
    };
    let stops = [
        stop(0.0, left),
        stop(edge, 1.0),
        stop(1.0 - edge, 1.0),
        stop(1.0, right),
    ];
    unsafe {
        let stops = target
            .rt
            .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            .ok()?;
        target
            .rt
            .CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: x, Y: 0.0 },
                    endPoint: Vector2 { X: x + width, Y: 0.0 },
                },
                None,
                &stops,
            )
            .ok()
    }
}

/// The marquee waits this long at each end, in milliseconds.
const MARQUEE_PAUSE_MS: u64 = 1400;
/// The marquee travels this many DIPs per second.
const MARQUEE_SPEED: f64 = 24.0;

/// A title's horizontal scroll offset after `elapsed`, in DIPs.
fn marquee_offset(elapsed: Duration, span: f32) -> f32 {
    if span <= 0.0 {
        return 0.0;
    }
    let pause = MARQUEE_PAUSE_MS as f64 / 1000.0;
    let span64 = f64::from(span);
    let travel = span64 / MARQUEE_SPEED;
    let cycle = 2.0 * (pause + travel);
    let t = elapsed.as_secs_f64() % cycle;
    if t < pause {
        0.0
    } else if t < pause + travel {
        ((t - pause) / travel * span64) as f32
    } else if t < 2.0 * pause + travel {
        span
    } else {
        ((cycle - t) / travel * span64) as f32
    }
}

/// Whether the marquee is between its end pauses at `elapsed`.
fn marquee_moving(elapsed: Duration, span: f32) -> bool {
    if span <= 0.0 {
        return false;
    }
    let pause = MARQUEE_PAUSE_MS as f64 / 1000.0;
    let travel = f64::from(span) / MARQUEE_SPEED;
    let cycle = 2.0 * (pause + travel);
    let t = elapsed.as_secs_f64() % cycle;
    (t >= pause && t < pause + travel) || (t >= 2.0 * pause + travel && t < cycle)
}

/// A playback time as `m:ss`, with no leading zero on the minutes.
fn playback_time(ms: u32) -> Short {
    let seconds = u64::from(ms) / 1000;
    Short::new(format_args!("{}:{:02}", seconds / 60, seconds % 60))
}

/// The timeline position shown at `now`, advanced only while playing.
fn timeline_position(base: u32, duration: u32, playing: bool, elapsed: Duration) -> u32 {
    if duration == 0 {
        return 0;
    }
    let base = base.min(duration);
    if !playing {
        return base;
    }
    let advance = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    u64::from(base).saturating_add(advance).min(u64::from(duration)) as u32
}

#[allow(clippy::too_many_arguments)]
fn draw_hover_timeline(
    target: &mut Target,
    formats: &Formats,
    palette: &Palette,
    (left, right): (f32, f32),
    y: f32,
    position_ms: u32,
    duration_ms: u32,
    scale: f32,
) {
    let snap = |dip: f32| (dip * scale).round() / scale;
    let track_left = snap(left + HOVER_TIMELINE_KNOB);
    let track_right = snap(right - HOVER_TIMELINE_KNOB);
    let track_top = snap(y + HOVER_TIMELINE_TRACK_Y);
    let track_bottom = snap(track_top + HOVER_TIMELINE_TRACK);
    let fraction = if duration_ms > 0 {
        position_ms.min(duration_ms) as f32 / duration_ms as f32
    } else {
        0.0
    };
    let knob_x = snap(track_left + (track_right - track_left) * fraction).clamp(track_left, track_right);
    unsafe {
        target.brush.SetColor(&palette.divider);
        target.rt.FillRoundedRectangle(
            &rounded(
                rect(track_left, track_top, track_right, track_bottom),
                HOVER_TIMELINE_TRACK / 2.0,
            ),
            &target.brush,
        );
        if knob_x > track_left {
            target.brush.SetColor(&palette.accent);
            let width = knob_x - track_left;
            target.rt.FillRoundedRectangle(
                &rounded(
                    rect(track_left, track_top, knob_x, track_bottom),
                    (HOVER_TIMELINE_TRACK / 2.0).min(width / 2.0),
                ),
                &target.brush,
            );
        }
        target.brush.SetColor(&palette.accent);
        target.rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 {
                    X: knob_x,
                    Y: (track_top + track_bottom) / 2.0,
                },
                radiusX: HOVER_TIMELINE_KNOB,
                radiusY: HOVER_TIMELINE_KNOB,
            },
            &target.brush,
        );
        target.brush.SetColor(&palette.subtext);
    }
    let position = playback_time(position_ms);
    let duration = playback_time(duration_ms);
    let time_top = y + HOVER_TIMELINE_TIME_Y;
    text(
        &target.rt,
        &target.brush,
        &formats.hover_time,
        position.as_str(),
        rect(
            left,
            time_top,
            left + HOVER_WIDTH / 2.0,
            time_top + HOVER_TIMELINE_TIME_H,
        ),
    );
    text(
        &target.rt,
        &target.brush,
        &formats.hover_time_right,
        duration.as_str(),
        rect(
            right - HOVER_WIDTH / 2.0,
            time_top,
            right,
            time_top + HOVER_TIMELINE_TIME_H,
        ),
    );
}

fn draw_layout(target: &Target, layout: &IDWriteTextLayout, x: f32, y: f32) {
    unsafe {
        target.rt.DrawTextLayout(
            Vector2 { X: x, Y: y },
            layout,
            &target.brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
    }
}

/// Draws a hover row's icon, using the same icon kinds as a dock button.
#[allow(clippy::too_many_arguments)]
fn draw_hover_icon(
    target: &mut Target,
    formats: &Formats,
    palette: &Palette,
    plugins: &crate::plugins::Host,
    icons: &HashMap<String, Arc<IconPixels>>,
    key: crate::plugins::SectionKey,
    icon: &wisp_plugin_api::Icon,
    bounds: D2D_RECT_F,
) -> Result<()> {
    use wisp_plugin_api::Icon;
    if let Icon::App(id) = icon
        && let Some((key, pixels)) = icons
            .get_key_value(id.as_str())
            .or_else(|| icons.iter().find(|(key, _)| key.eq_ignore_ascii_case(id.as_str())))
    {
        return draw_app_bitmap(target, Some(key), pixels, bounds, 1.0);
    }
    if let Icon::Custom(id) | Icon::CustomAccent(id) = icon
        && let Some(source) = plugins.icon(key.plugin(), *id)
    {
        let accent = matches!(icon, Icon::CustomAccent(_));
        let tint = if accent { palette.accent } else { palette.icon };
        let rgb = if source.mask {
            [tint.r, tint.g, tint.b].map(|channel| (channel * 255.0).round() as u8)
        } else {
            [0; 3]
        };
        let cache_key = (key.plugin(), *id, accent && source.mask);
        if target
            .plugin_icons
            .get(&cache_key)
            .is_none_or(|cached| cached.tint != rgb || cached.source.as_ptr() != Arc::as_ptr(source))
        {
            let bitmap = plugin_bitmap(&target.rt, source.side, &source.bgra(rgb))?;
            target.plugin_icons.insert(
                cache_key,
                PluginBitmap {
                    source: Arc::downgrade(source),
                    tint: rgb,
                    bitmap,
                },
            );
        }
        crate::render::draw_icon(
            &target.rt,
            &target.plugin_icons[&cache_key].bitmap,
            &bounds,
            if source.mask { tint.a } else { 1.0 },
        );
        return Ok(());
    }
    let (label, format, color) = match icon {
        Icon::Label(label) => (label.as_str(), &formats.value, palette.accent),
        _ => (crate::plugins::icon_glyph(icon), &formats.chevron, palette.icon),
    };
    unsafe { target.brush.SetColor(&color) };
    text(&target.rt, &target.brush, format, label, bounds);
    Ok(())
}

// ---------------------------------------------------------------------------

/// The desktop pill's dots and spacing, in DIPs.
const DESKTOP_PAD: f32 = 10.0;
const DESKTOP_DOT: f32 = 6.0;
const DESKTOP_DOT_CURRENT: f32 = 16.0;
const DESKTOP_GAP: f32 = 5.0;
const DESKTOP_LABEL_GAP: f32 = 9.0;

/// Reuses an app bitmap until its pixel allocation or render target changes.
fn app_bitmap(target: &mut Target, key: &str, pixels: &Arc<IconPixels>) -> Result<ID2D1Bitmap> {
    Ok(cached_app_bitmap(&target.rt, &mut target.bitmaps, key, pixels)?.clone())
}

fn cached_app_bitmap<'a>(
    rt: &ID2D1HwndRenderTarget,
    bitmaps: &'a mut HashMap<String, (Arc<IconPixels>, ID2D1Bitmap)>,
    key: &str,
    pixels: &Arc<IconPixels>,
) -> Result<&'a ID2D1Bitmap> {
    if bitmaps.get(key).is_none_or(|(old, _)| !Arc::ptr_eq(old, pixels)) {
        bitmaps.insert(key.to_owned(), (pixels.clone(), create_app_bitmap(rt, pixels)?));
    }
    Ok(&bitmaps[key].1)
}

fn create_app_bitmap(rt: &ID2D1HwndRenderTarget, pixels: &IconPixels) -> Result<ID2D1Bitmap> {
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: pixels.width,
                height: pixels.height,
            },
            Some(pixels.bgra.as_ptr().cast()),
            pixels.width * 4,
            &D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            },
        )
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
fn rounded(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    }
}

/// The rounded highlight behind a hovered or active slot or part.
fn tile(target: &Target, frame: &Frame, left: f32, right: f32, color: &D2D1_COLOR_F) {
    tile_span(
        target,
        frame,
        (left, TILE_TOP * frame.layout_scale),
        (right, TILE_BOTTOM * frame.layout_scale),
        color,
    );
}

fn tile_span(
    target: &Target,
    frame: &Frame,
    (left, top): (f32, f32),
    (right, bottom): (f32, f32),
    color: &D2D1_COLOR_F,
) {
    unsafe {
        target.brush.SetColor(color);
        target.rt.FillRoundedRectangle(
            &rounded(
                frame.snap_rect(left, top, right, bottom),
                TILE_RADIUS * frame.layout_scale,
            ),
            &target.brush,
        );
    }
}

/// How many steps a leak fades over, from the edge it comes from.
const LEAK_ROWS: usize = 8;

const LEAK_PIXELS: usize = crate::theme::LEAK_STRETCHES * LEAK_ROWS;

struct LeakBitmap {
    edge: logic::Edge,
    leak: crate::theme::Leak,
    pixels: [u32; LEAK_PIXELS],
    bitmap: ID2D1Bitmap,
}

/// The dock's own resources on the launcher's target. Its shapes come from the target's
/// own factory: Direct2D drops a whole frame that holds another factory's.
fn shared_target<'a>(
    slot: &'a mut Option<Target>,
    rt: &ID2D1HwndRenderTarget,
    palette: &Palette,
) -> Result<&'a mut Target> {
    if slot.as_ref().is_none_or(|t| t.rt != *rt) {
        *slot = Some(Target {
            rt: rt.clone(),
            factory: unsafe { rt.GetFactory()? },
            brush: unsafe { rt.CreateSolidColorBrush(&palette.text, None)? },
            rim: crate::theme::Rim::default(),
            leak: None,
            bitmaps: HashMap::new(),
            shield_bitmap: None,
            tray: HashMap::new(),
            art: HashMap::new(),
            plugin_icons: HashMap::new(),
            card_graphs: HashMap::new(),
            compact_art: HashMap::new(),
            app_ids: AppIds::default(),
            size: D2D_SIZE_U::default(),
        });
    }
    Ok(slot.as_mut().unwrap())
}

/// Light from past the inner edge, fading across the glass.
fn light_leak(target: &mut Target, edge: logic::Edge, leak: &crate::theme::Leak, palette: &Palette, opacity: f32) {
    // Dusk and dark glass soften the light beneath their pale text.
    let ink = ((palette.text.r - 0.15) / 0.75).clamp(0.0, 1.0);
    let leak = &leak.scaled(1.0 - 0.35 * ink);
    if target
        .leak
        .as_ref()
        .is_none_or(|old| old.edge != edge || old.leak != *leak)
    {
        let (width, height, pixels) = leak_bitmap_pixels(edge, leak);
        let cached = target.leak.take().filter(|old| old.edge.vertical() == edge.vertical());
        target.leak = if cached.as_ref().is_some_and(|old| old.pixels == pixels) {
            cached.map(|old| LeakBitmap {
                edge,
                leak: *leak,
                ..old
            })
        } else {
            update_leak_bitmap(&target.rt, (edge, *leak), width, height, pixels, cached).ok()
        };
    }
    let Some(cached) = &target.leak else { return };
    unsafe {
        let size = target.rt.GetSize();
        target.rt.DrawBitmap(
            &cached.bitmap,
            Some(&D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: size.width,
                bottom: size.height,
            }),
            opacity,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
}

fn leak_bitmap_pixels(edge: logic::Edge, leak: &crate::theme::Leak) -> (u32, u32, [u32; LEAK_PIXELS]) {
    const ALONG: usize = crate::theme::LEAK_STRETCHES;
    let mut grid = [[0; ALONG]; LEAK_ROWS];
    leak.pixels(&mut grid);
    let mut pixels = [0; LEAK_PIXELS];
    if edge == logic::Edge::Bottom {
        pixels.copy_from_slice(grid.as_flattened());
        (ALONG as u32, LEAK_ROWS as u32, pixels)
    } else {
        for (y, line) in pixels.as_chunks_mut::<LEAK_ROWS>().0.iter_mut().enumerate() {
            for (x, pixel) in line.iter_mut().enumerate() {
                let row = if edge == logic::Edge::Left {
                    LEAK_ROWS - 1 - x
                } else {
                    x
                };
                *pixel = grid[row][y];
            }
        }
        (LEAK_ROWS as u32, ALONG as u32, pixels)
    }
}

fn update_leak_bitmap(
    rt: &ID2D1HwndRenderTarget,
    (edge, leak): (logic::Edge, crate::theme::Leak),
    width: u32,
    height: u32,
    pixels: [u32; LEAK_PIXELS],
    cached: Option<LeakBitmap>,
) -> Result<LeakBitmap> {
    let pitch = width * 4;
    let data = pixels.as_ptr().cast();
    let bitmap = unsafe {
        if let Some(old) = cached {
            crate::util::perf::event("leak_bitmap_update");
            old.bitmap.CopyFromMemory(None, data, pitch)?;
            old.bitmap
        } else {
            let properties = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            crate::util::perf::event("leak_bitmap_create");
            rt.CreateBitmap(D2D_SIZE_U { width, height }, Some(data), pitch, &properties)?
        }
    };
    Ok(LeakBitmap {
        edge,
        leak,
        pixels,
        bitmap,
    })
}

/// DWM rounds the corners and draws the backdrop; this only tints it.
fn background(target: &mut Target, palette: &Palette) {
    crate::theme::paint_background_with(&target.rt, &target.brush, palette, &mut target.rim);
}

/// Draws a notification icon centered on (`x`, `y`). Its pixels are made
/// for this DPI, so they map one to one onto the screen.
fn tray_icon(target: &mut Target, dpi: u32, shown: &Shown, x: f32, y: f32, opacity: f32, zoom: f32) -> Result<()> {
    let Some(pixels) = &shown.pixels else { return Ok(()) };
    let key = shown.icon.key();
    let scale = dpi as f32 / 96.0;
    let stale = target.tray.get(&key).is_none_or(|(old, _)| !Arc::ptr_eq(old, pixels));
    unsafe {
        if stale {
            let bitmap = create_app_bitmap(&target.rt, pixels)?;
            target.tray.insert(key, (pixels.clone(), bitmap));
        }
        let (width, height) = (
            pixels.width as f32 / scale * motion::zoom(opacity) * zoom,
            pixels.height as f32 / scale * motion::zoom(opacity) * zoom,
        );
        let left = ((x - width / 2.0) * scale).round() / scale;
        let top = ((y - height / 2.0) * scale).round() / scale;
        target.rt.DrawBitmap(
            &target.tray[&key].1,
            Some(&rect(left, top, left + width, top + height)),
            opacity,
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            None,
        );
    }
    Ok(())
}

fn draw_app_bitmap(
    target: &mut Target,
    key: Option<&str>,
    pixels: &Arc<IconPixels>,
    area: D2D_RECT_F,
    opacity: f32,
) -> Result<()> {
    let bitmap = if let Some(key) = key {
        cached_app_bitmap(&target.rt, &mut target.bitmaps, key, pixels)?
    } else {
        if target
            .shield_bitmap
            .as_ref()
            .is_none_or(|(old, _)| !Arc::ptr_eq(old, pixels))
        {
            target.shield_bitmap = Some((pixels.clone(), create_app_bitmap(&target.rt, pixels)?));
        }
        &target.shield_bitmap.as_ref().unwrap().1
    };
    crate::render::draw_icon(&target.rt, bitmap, &area, opacity);
    Ok(())
}

fn draw_flyout(target: &mut Target, frame: &FlyoutFrame, label_format: Option<&IDWriteTextFormat>) -> Result<()> {
    background(target, frame.palette);
    let shown = || frame.hidden.iter().map(|&index| &frame.tray[index]);
    target.tray.retain(|key, _| {
        shown().any(|shown| shown.icon.key() == *key)
            || frame.tray_exits.iter().any(|exit| exit.shown.icon.key() == *key)
    });
    let scale = frame.dpi as f32 / 96.0;
    let snap = |dip: f32| (dip * scale).round() / scale;
    for (index, icon) in shown().enumerate() {
        let cell = frame
            .geometry
            .cell(index, frame.tray_motion.get(&icon.icon.key()), frame.now);
        if frame.geometry.published_icon(&cell).is_none() {
            continue;
        }
        let [hl, ht, hr, hb] = cell.row;
        if frame.hover == Some(index) {
            unsafe {
                target.brush.SetColor(&frame.palette.row_selected);
                target.rt.FillRoundedRectangle(
                    &rounded(
                        rect(snap(hl + 2.0), snap(ht + 2.0), snap(hr - 2.0), snap(hb - 2.0)),
                        TILE_RADIUS,
                    ),
                    &target.brush,
                );
            }
        }
        draw_flyout_icon(target, frame, icon, &cell)?;
        if let (Some(format), Some([left, top, right, bottom]), Some((label, _))) =
            (label_format, cell.label, frame.labels.get(frame.hidden[index]))
        {
            let mut base = Matrix3x2::identity();
            unsafe {
                target.rt.GetTransform(&mut base);
                target.rt.SetTransform(&Matrix3x2::translation(left, top));
                target.brush.SetColor(&D2D1_COLOR_F {
                    a: frame.palette.text.a * cell.opacity,
                    ..frame.palette.text
                });
            }
            text(
                &target.rt,
                &target.brush,
                format,
                label,
                rect(0.0, 0.0, right - left, bottom - top),
            );
            unsafe { target.rt.SetTransform(&base) };
        }
    }
    for exit in frame.tray_exits.iter().filter(|exit| exit.motion.cell.is_some()) {
        let cell = frame.geometry.cell(0, Some(&exit.motion), frame.now);
        if frame.geometry.published_icon(&cell).is_some() {
            draw_flyout_icon(target, frame, &exit.shown, &cell)?;
        }
    }
    Ok(())
}

fn draw_flyout_icon(target: &mut Target, frame: &FlyoutFrame, icon: &Shown, cell: &motion::FlyoutCell) -> Result<()> {
    let [left, top, right, bottom] = cell.icon;
    tray_icon(
        target,
        frame.dpi,
        icon,
        (left + right) / 2.0,
        (top + bottom) / 2.0,
        cell.opacity,
        1.0,
    )
}

/// A one-pixel rule across the row at `x`, turning with the dock's edge.
fn separator(target: &Target, frame: &Frame, x: f32, opacity: f32) {
    let hairline = frame.hairline();
    let x = frame.snap(x - hairline / 2.0);
    let center = frame.layout.cross(frame.layout_scale) / 2.0;
    let half = 6.0 * frame.layout_scale;
    unsafe {
        target.brush.SetColor(&D2D1_COLOR_F {
            a: opacity * if frame.palette.text.r > 0.5 { 0.14 } else { 0.12 },
            ..frame.palette.text
        });
        let area = if frame.edge.vertical() {
            frame.snap_rect(center - half, x, center + half, x + hairline)
        } else {
            frame.snap_rect(x, center - half, x + hairline, center + half)
        };
        target.rt.FillRectangle(&area, &target.brush);
    }
}

unsafe fn draw(target: &mut Target, formats: &Formats, frame: &Frame) -> Result<()> {
    unsafe {
        let Frame {
            palette: p,
            items,
            icons,
            app_icon_size,
            scroll,
            ..
        } = frame;
        // The launcher may already have transformed the target. Every band is
        // placed relative to that transform, then the original is restored.
        let mut base = Matrix3x2::identity();
        if frame.edge.vertical() {
            target.rt.GetTransform(&mut base);
        }
        let running = frame.layout.apps.count;
        // The apps stay inside their place while it opens or closes.
        let place = |section| frame.layout.shown.and_then(|shown| shown.block(section)).copied();
        let apps_place = place(logic::Section::Apps).filter(|block| block.resizing);
        let apps_clip = begin_fade(target, frame, base, apps_place, 1.0);
        let divider = frame.layout.shown.map_or(1.0, |shown| shown.divider);
        let half = logic::separator_width(frame.layout_scale) / 2.0;
        if frame.layout.apps.divider() {
            let x = frame.layout.left(frame.layout.apps.pinned + 1, frame.layout_scale) - half;
            separator(target, frame, x, divider);
        } else if frame.layout.shown.is_some() && divider > 0.0 && running > 0 && frame.layout.apps.pinned == running {
            let last = frame.layout.left(running, frame.layout_scale);
            let x = last + frame.layout.button_step(running, frame.layout_scale) + half;
            separator(target, frame, x, divider);
        }
        let foreground = GetForegroundWindow().0 as isize;
        let now = frame.now;
        let has_attention = !frame.attention.is_empty();
        let root_foreground = if has_attention || frame.buttons.is_some() {
            crate::commands::open_windows::root_owner(foreground)
        } else {
            0
        };
        let pulse_now = now;
        target.bitmaps.retain(|key, _| icons.contains_key(key));
        draw_app_exits(target, formats, frame, base)?;
        for index in 1..=running {
            let button = index
                .checked_sub(1)
                .and_then(|i| super::presenter::ButtonView::at(items, frame.buttons, i + scroll));
            let item = button.map(|button| button.item);
            let windows = button.map_or(&[][..], super::presenter::ButtonView::windows);
            let labelled = frame.buttons.is_some() && item.is_some() && !frame.layout.icon_only(index);
            let transition = item.and_then(|item| frame.app_motion.get(&item.key));
            let (draw_x, mut opacity) =
                motion::app_slot(frame.layout, index, *scroll, frame.layout_scale, transition, now);
            if let Some(button) = frame.layout.shown.and_then(|shown| shown.buttons.get(index - 1)) {
                opacity *= button.opacity;
            }
            let [_, cross, _, _] = frame.layout.button_rect(index, frame.layout_scale);
            let slot = if frame.edge.vertical() {
                target.rt.SetTransform(&frame.band(base, draw_x, cross));
                frame.layout.button_cross(index, frame.layout_scale)
            } else {
                frame.layout.button_step(index, frame.layout_scale)
            };
            let active = windows
                .iter()
                .any(|window| window.hwnd == foreground || (labelled && window.hwnd == root_foreground));
            if labelled && active {
                tile(
                    target,
                    frame,
                    draw_x + 2.0 * frame.layout_scale,
                    draw_x + slot - 2.0 * frame.layout_scale,
                    &p.tile,
                );
            }
            let attention = if has_attention {
                frame.attention.pulse_at(
                    windows
                        .iter()
                        .map(|window| window.hwnd)
                        .filter(|&hwnd| hwnd != foreground && hwnd != root_foreground),
                    pulse_now,
                )
            } else {
                None
            };
            if let Some(pulse) = attention {
                let pulse = if frame.animations_enabled { pulse } else { 0.0 };
                let fill = attention_tile_color(p, pulse, opacity);
                tile(
                    target,
                    frame,
                    draw_x + 2.0 * frame.layout_scale,
                    draw_x + slot - 2.0 * frame.layout_scale,
                    &fill,
                );
            }
            let progress = frame
                .hover_levels
                .get(index)
                .map_or(0.0, |level| level.value(frame.now));
            if progress > 0.0 {
                let mut color = p.row_selected;
                color.a *= progress * opacity;
                tile(
                    target,
                    frame,
                    draw_x + 2.0 * frame.layout_scale,
                    draw_x + slot - 2.0 * frame.layout_scale,
                    &color,
                );
            }
            let lift = if item.is_some() { 2.0 * progress } else { 0.0 };
            let icon_size = *app_icon_size * motion::zoom(opacity);
            let [left, top, right, bottom] =
                frame
                    .layout
                    .app_icon_bounds(index, draw_x, frame.layout_scale, icon_size, lift);
            let icon_rect = frame.snap_rect(left, top, right, bottom);
            let Some(button) = button else { continue };
            let item = button.item;
            let lifted = begin_lift(target, frame, frame.lift_app(item.app.id.as_str()), icon_rect);
            let icon = if item.is_uac {
                frame.shield.as_ref().map(|pixels| (None, pixels))
            } else {
                icons
                    .get_key_value(&item.app.id)
                    .or_else(|| item.exe_icon.as_ref().and_then(|key| icons.get_key_value(key)))
                    .map(|(key, pixels)| (Some(key.as_str()), pixels))
            };
            if let Some((key, pixels)) = icon {
                draw_app_bitmap(target, key, pixels, icon_rect, opacity)?;
            } else {
                let mut tile_color = p.tile;
                tile_color.a *= opacity;
                target.brush.SetColor(&tile_color);
                target.rt.FillRoundedRectangle(&rounded(icon_rect, 6.0), &target.brush);
                let mut text_color = p.text;
                text_color.a *= opacity;
                target.brush.SetColor(&text_color);
                let initial = initial(&item.app.name);
                text(&target.rt, &target.brush, &formats.letter, initial.as_str(), icon_rect);
            }
            end_lift(target, lifted);
            if labelled {
                let padding = super::presenter::PADDING * frame.layout_scale;
                let label_left = right + padding;
                let label_right = draw_x + slot - padding;
                if label_right > label_left {
                    let mut color = p.text;
                    color.a *= opacity;
                    target.brush.SetColor(&color);
                    let area = frame.snap_rect(label_left, 0.0, label_right, logic::height(frame.layout_scale));
                    target.rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
                    text(&target.rt, &target.brush, &formats.thumb_row, button.title(), area);
                    target.rt.PopAxisAlignedClip();
                }
            }
            if !windows.is_empty() {
                // A dot for running apps, an amber pill when waiting on the user, a longer
                // accent dash for the foreground one, and a second mark for extra windows.
                const GAP: f32 = 2.0;
                let mut marks_buf = [(0.0f32, p.indicator); 2];
                let marks: &[(f32, D2D1_COLOR_F)] = match (active, attention.is_some(), windows.len() > 1) {
                    (true, true, _) => {
                        marks_buf = [(11.0, p.accent), (8.0, p.warning)];
                        &marks_buf
                    }
                    (true, false, false) => {
                        marks_buf[0] = (11.0, p.accent);
                        &marks_buf[..1]
                    }
                    (true, false, true) => {
                        marks_buf = [(11.0, p.accent), (3.0, p.indicator)];
                        &marks_buf
                    }
                    (false, true, false) => {
                        marks_buf[0] = (8.0, p.warning);
                        &marks_buf[..1]
                    }
                    (false, true, true) => {
                        marks_buf = [(8.0, p.warning), (3.0, p.indicator)];
                        &marks_buf
                    }
                    (false, false, false) => {
                        marks_buf[0] = (3.0, p.indicator);
                        &marks_buf[..1]
                    }
                    (false, false, true) => {
                        marks_buf = [(3.0, p.indicator), (3.0, p.indicator)];
                        &marks_buf
                    }
                };
                let total = marks.iter().map(|&(w, _)| w).sum::<f32>() + GAP * (marks.len() - 1) as f32;
                let center = if labelled {
                    (left + right) / 2.0
                } else {
                    draw_x + slot / 2.0
                };
                let mut left = center - total / 2.0 * frame.layout_scale;
                for &(width, mut indicator) in marks {
                    indicator.a *= opacity;
                    target.brush.SetColor(&indicator);
                    target.rt.FillRoundedRectangle(
                        &rounded(
                            frame.snap_rect(
                                left,
                                INDICATOR_TOP * frame.layout_scale,
                                left + width * frame.layout_scale,
                                (INDICATOR_TOP + 3.0) * frame.layout_scale,
                            ),
                            1.5 * frame.layout_scale,
                        ),
                        &target.brush,
                    );
                    left += (width + GAP) * frame.layout_scale;
                }
            }
        }
        if frame.edge.vertical() {
            target.rt.SetTransform(&base);
        }
        end_fade(target, apps_clip);
        draw_launcher(target, formats, frame, base);
        if frame.edge.vertical() {
            target.rt.SetTransform(&base);
        }
        Ok(())
    }
}

/// Apps and labelled buttons that left, under the ones closing in on them.
unsafe fn draw_app_exits(target: &mut Target, formats: &Formats, frame: &Frame, base: Matrix3x2) -> Result<()> {
    unsafe {
        let running = frame.layout.apps.count;
        let p = frame.palette;
        let cross = frame
            .layout
            .cross_left(frame.layout.apps.cross(frame.layout_scale), frame.layout_scale);
        let slot = if frame.edge.vertical() {
            frame.layout.apps.cross(frame.layout_scale)
        } else {
            frame.layout.apps.step(frame.layout_scale)
        };
        let apps_left = frame
            .layout
            .section_left(logic::Section::Apps, frame.layout_scale)
            .unwrap_or_default();
        // The place that closes keeps what left with it inside.
        let closing = frame
            .layout
            .shown
            .and_then(|shown| shown.block(logic::Section::Apps))
            .is_some_and(|block| block.resizing);
        let last = if closing { f32::INFINITY } else { running as f32 };
        for exit in frame.app_exits {
            let (position, opacity, _) = exit.motion.value(frame.now);
            let slot_at = position - frame.scroll as f32;
            // A button leaves its place, or only its title when its pin stays.
            let (button, pin_stays) = match (&exit.button, frame.layout.shown) {
                (None, _) => (None, false),
                (Some((key, title)), Some(shown)) => match (shown.closing(running, *key), shown.emptied(running, *key))
                {
                    (Some(place), _) => (Some((place, title)), false),
                    (None, Some(place)) => (Some((place, title)), true),
                    (None, None) => continue,
                },
                (Some(_), None) => continue,
            };
            if opacity <= 0.0 || button.is_none() && !(-1.0..=last).contains(&slot_at) {
                continue;
            }
            let along = match button {
                Some((place, _)) => apps_left + place.left,
                None => frame.layout.app_exit_left(position, frame.scroll, frame.layout_scale),
            };
            if frame.edge.vertical() {
                let cross = button.map_or(cross, |_| frame.layout.button_rect(1, frame.layout_scale)[1]);
                target.rt.SetTransform(&frame.band(base, along, cross));
            }
            let size = frame.app_icon_size * motion::zoom(opacity);
            let top = ICON_CENTER_Y * frame.layout_scale - size / 2.0;
            let padding = super::presenter::PADDING * frame.layout_scale;
            let labelled = button.filter(|(place, _)| pin_stays || place.key.window != 0);
            let left = along + labelled.map_or((slot - size) / 2.0, |_| padding);
            let rect = frame.snap_rect(left, top, left + size, top + size);
            if let Some((place, title)) = labelled {
                let end = if frame.edge.vertical() {
                    frame.layout.button_cross(1, frame.layout_scale)
                } else {
                    place.width
                };
                let (start, end) = (left + size + padding, along + end - padding);
                if end > start {
                    let mut color = p.text;
                    color.a *= opacity;
                    target.brush.SetColor(&color);
                    let area = frame.snap_rect(start, 0.0, end, logic::height(frame.layout_scale));
                    target.rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
                    text(&target.rt, &target.brush, &formats.thumb_row, title, area);
                    target.rt.PopAxisAlignedClip();
                }
            }
            if pin_stays {
                continue;
            }
            let icon = if exit.key.is_none() {
                frame.shield.as_ref().map(|pixels| (None, pixels))
            } else {
                frame
                    .icons
                    .get_key_value(&exit.app.id)
                    .or_else(|| exit.exe_icon.as_ref().and_then(|key| frame.icons.get_key_value(key)))
                    .map(|(key, pixels)| (Some(key.as_str()), pixels))
            };
            if let Some((key, pixels)) = icon {
                draw_app_bitmap(target, key, pixels, rect, opacity)?;
            } else {
                let mut tile_color = p.tile;
                tile_color.a *= opacity;
                target.brush.SetColor(&tile_color);
                target.rt.FillRoundedRectangle(&rounded(rect, 6.0), &target.brush);
                let mut text_color = p.text;
                text_color.a *= opacity;
                target.brush.SetColor(&text_color);
                let initial = initial(&exit.app.name);
                text(&target.rt, &target.brush, &formats.letter, initial.as_str(), rect);
            }
        }
        if frame.edge.vertical() {
            target.rt.SetTransform(&base);
        }
        Ok(())
    }
}

/// The search button, also while its place opens or closes.
fn draw_launcher(target: &mut Target, formats: &Formats, frame: &Frame, base: Matrix3x2) {
    let (row, scale) = (frame.layout, frame.layout_scale);
    let block = row
        .shown
        .and_then(|shown| shown.block(logic::Section::Launcher))
        .copied();
    if !row.launcher && block.is_none() {
        return;
    }
    let fade = block.filter(|block| block.opacity < 1.0);
    let layer = begin_fade(target, frame, base, fade, fade.map_or(1.0, |block| block.opacity));
    let along = block.map_or_else(|| row.left(0, scale), |block| block.left);
    if frame.edge.vertical() {
        let cross = row.button_rect(0, scale)[1];
        unsafe { target.rt.SetTransform(&frame.band(base, along, cross)) };
    }
    let level = frame.hover_levels.first().map_or(0.0, |level| level.value(frame.now));
    if level > 0.0 {
        let slot = if frame.edge.vertical() {
            row.button_cross(0, scale)
        } else {
            row.button_step(0, scale)
        };
        let mut color = frame.palette.row_selected;
        color.a *= level;
        tile(target, frame, along + 2.0 * scale, along + slot - 2.0 * scale, &color);
    }
    let [left, top, right, bottom] = row.app_icon_bounds(0, along, scale, frame.app_icon_size, 0.0);
    let area = frame.snap_rect(left, top, right, bottom);
    // A quiet search affordance leaves the accent to the running indicator.
    let lifted = begin_lift(target, frame, frame.lift_section(logic::Section::Launcher), area);
    unsafe { target.brush.SetColor(&frame.palette.icon) };
    text(&target.rt, &target.brush, &formats.search, "\u{E721}", area);
    end_lift(target, lifted);
    end_fade(target, layer);
}

fn text(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    format: &IDWriteTextFormat,
    text: &str,
    area: D2D_RECT_F,
) {
    with_utf16(text, |text| unsafe {
        rt.DrawText(
            text,
            format,
            &area,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    });
}

/// A few characters formatted where they are drawn, without the heap: a
/// percentage or a tile's initial. Anything past its room is cut.
#[derive(Default)]
struct Short {
    bytes: [u8; 24],
    len: usize,
}

impl Short {
    fn new(args: std::fmt::Arguments) -> Self {
        let mut short = Self::default();
        // Text that ran out of room keeps what fit.
        let _ = std::fmt::Write::write_fmt(&mut short, args);
        short
    }

    fn as_str(&self) -> &str {
        // Only whole characters are ever written.
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl std::fmt::Write for Short {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let room = &mut self.bytes[self.len..];
        let fits = text.floor_char_boundary(text.len().min(room.len()));
        room[..fits].copy_from_slice(&text.as_bytes()[..fits]);
        self.len += fits;
        if fits == text.len() {
            Ok(())
        } else {
            Err(std::fmt::Error)
        }
    }
}

/// The capital a fallback tile shows for an app with no icon.
fn initial(name: &str) -> Short {
    Short::new(format_args!("{}", name.chars().next().unwrap_or('?').to_uppercase()))
}

/// Segoe Fluent Icons speaker: muted, silent, or one to three waves.
fn volume_glyph(percent: u32, muted: bool) -> &'static str {
    match (muted, percent) {
        (true, _) => "\u{E74F}",
        (_, 0) => "\u{E992}",
        (_, 1..=33) => "\u{E993}",
        (_, 34..=66) => "\u{E994}",
        _ => "\u{E995}",
    }
}

/// Segoe Fluent Icons battery in tenths, from Battery0 (U+EBA0) or BatteryCharging0 (U+EBAB).
fn battery_glyph(percent: u32, charging: bool) -> Option<char> {
    let first = if charging { 0xEBAB } else { 0xEBA0 };
    char::from_u32(first + (percent.min(100) + 5) / 10)
}

#[allow(clippy::too_many_arguments)]
fn draw_plugin_button(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    key: crate::plugins::SectionKey,
    part: u8,
    revision: crate::plugins::Revision,
    button: &wisp_plugin_api::Button,
    bounds: (f32, f32),
) -> Result<()> {
    let (left, right) = bounds;
    let scale = frame.layout_scale;
    if let Some(graph) = &button.graph {
        // The sparkline sits in a quiet well, so a calm, low line still reads
        // as a graph rather than a rule. Across the bottom the chip is twice
        // as wide; down a side it stays a square inside the normal button.
        let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * scale;
        let well = if frame.edge.vertical() {
            let (centre, half) = ((left + right) / 2.0, 14.0 * scale);
            rect(centre - half, middle - half, centre + half, middle + half)
        } else {
            rect(
                left + 3.0 * scale,
                middle - 14.0 * scale,
                right - 3.0 * scale,
                middle + 14.0 * scale,
            )
        };
        unsafe {
            target.brush.SetColor(&D2D1_COLOR_F {
                a: 0.06,
                ..frame.palette.text
            });
            target
                .rt
                .FillRoundedRectangle(&rounded(well, 7.0 * scale), &target.brush);
        }
        let plot = rect(
            well.left + 6.0 * scale,
            well.top + 7.0 * scale,
            well.right - 6.0 * scale,
            well.bottom - 7.0 * scale,
        );
        return draw_graph_cached(
            target,
            frame.palette,
            (key, part),
            revision,
            graph,
            plot,
            scale,
            0.10,
            0.8,
            1.0,
        );
    }
    let opacity = if button.action.is_some() || button.scroll.is_some() {
        1.0
    } else {
        0.35
    };
    draw_plugin_icon(
        target,
        formats,
        frame,
        key,
        &button.icon,
        rect(left, TILE_TOP * scale, right, TILE_BOTTOM * scale),
        opacity,
    )
}

/// A section or button badge at the top right of the part's icon.
fn draw_badge(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    badge: wisp_plugin_api::Badge,
    right: f32,
    top: f32,
) -> Result<()> {
    use wisp_plugin_api::Badge;
    let scale = frame.layout_scale;
    let accent = frame.palette.accent;
    unsafe { target.brush.SetColor(&accent) };
    match badge {
        Badge::Dot => {
            let radius = 3.5 * scale;
            unsafe {
                target.rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: right, Y: top },
                        radiusX: radius,
                        radiusY: radius,
                    },
                    &target.brush,
                );
            }
        }
        Badge::Count(count) => {
            let label = if count > 99 {
                "99+".to_string()
            } else {
                count.to_string()
            };
            let height = 11.0 * scale;
            let width = (label.chars().count() as f32 * 4.8 + 6.0) * scale;
            let area = rect(
                right - width / 2.0,
                top - height / 2.0,
                right + width / 2.0,
                top + height / 2.0,
            );
            unsafe {
                target
                    .rt
                    .FillRoundedRectangle(&rounded(area, height / 2.0), &target.brush);
                let ink = if 0.2126 * accent.r + 0.7152 * accent.g + 0.0722 * accent.b > 0.6 {
                    D2D1_COLOR_F {
                        r: 0.05,
                        g: 0.05,
                        b: 0.05,
                        a: 1.0,
                    }
                } else {
                    D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    }
                };
                target.brush.SetColor(&ink);
            }
            text(&target.rt, &target.brush, &formats.badge_text, &label, area);
        }
    }
    Ok(())
}

fn draw_plugin_icon(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    key: crate::plugins::SectionKey,
    icon: &wisp_plugin_api::Icon,
    bounds: D2D_RECT_F,
    opacity: f32,
) -> Result<()> {
    use wisp_plugin_api::Icon;
    let half = 9.0 * frame.layout_scale;
    let x = frame.snap((bounds.left + bounds.right) / 2.0 - half);
    let y = frame.snap((bounds.top + bounds.bottom) / 2.0 - half);
    let icon_rect = rect(x, y, x + 2.0 * half, y + 2.0 * half);
    if let Icon::App(id) = icon {
        // Resolve only icons the host already knows.
        let resolved = target.app_ids.resolve(frame.apps, id.as_str());
        if let Some((key, pixels)) = resolved
            .and_then(|resolved| frame.icons.get_key_value(resolved))
            .or_else(|| frame.icons.get_key_value(id.as_str()))
            .or_else(|| {
                frame
                    .icons
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(id.as_str()))
            })
        {
            return draw_app_bitmap(target, Some(key), pixels, icon_rect, opacity);
        }
    }
    if let Icon::Custom(id) | Icon::CustomAccent(id) = icon
        && let Some(source) = frame.plugins.icon(key.plugin(), *id)
    {
        let accent = matches!(icon, Icon::CustomAccent(_));
        let tint = if accent {
            frame.palette.accent
        } else {
            frame.palette.icon
        };
        let rgb = if source.mask {
            [tint.r, tint.g, tint.b].map(|channel| (channel * 255.0).round() as u8)
        } else {
            [0; 3]
        };
        let cache_key = (key.plugin(), *id, accent && source.mask);
        if target
            .plugin_icons
            .get(&cache_key)
            .is_none_or(|cached| cached.tint != rgb || cached.source.as_ptr() != Arc::as_ptr(source))
        {
            let bitmap = plugin_bitmap(&target.rt, source.side, &source.bgra(rgb))?;
            target.plugin_icons.insert(
                cache_key,
                PluginBitmap {
                    source: Arc::downgrade(source),
                    tint: rgb,
                    bitmap,
                },
            );
        }
        crate::render::draw_icon(
            &target.rt,
            &target.plugin_icons[&cache_key].bitmap,
            &icon_rect,
            opacity * if source.mask { tint.a } else { 1.0 },
        );
        return Ok(());
    }
    let (label, format, color) = match icon {
        Icon::Label(label) => (label.as_str(), &formats.value, frame.palette.accent),
        _ => (plugin_glyph(icon), &formats.chevron, frame.palette.icon),
    };
    unsafe {
        target.brush.SetColor(&D2D1_COLOR_F {
            a: color.a * opacity,
            ..color
        })
    };
    text(&target.rt, &target.brush, format, label, bounds);
    Ok(())
}

pub(super) fn plugin_glyph(icon: &wisp_plugin_api::Icon) -> &str {
    use wisp_plugin_api::Icon;
    match icon {
        Icon::Label(label) => label.as_str(),
        _ => crate::plugins::icon_glyph(icon),
    }
}

fn plugin_bitmap(rt: &ID2D1HwndRenderTarget, side: u32, bgra: &[u8]) -> Result<ID2D1Bitmap> {
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: side,
                height: side,
            },
            Some(bgra.as_ptr().cast()),
            side * 4,
            &D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            },
        )
    }
}

/// Builds a graph's open line and closed area inside `bounds`. Samples run
/// oldest to newest, left to right, each a percentage of the height.
fn graph_geometry(
    factory: &ID2D1Factory,
    graph: &wisp_plugin_api::Graph,
    bounds: D2D_RECT_F,
) -> Result<(ID2D1PathGeometry, ID2D1PathGeometry)> {
    let samples = graph.samples();
    let (left, top, right, bottom) = (bounds.left, bounds.top, bounds.right, bounds.bottom);
    let (width, height) = ((right - left).max(0.0), (bottom - top).max(0.0));
    let point = |index: usize| {
        let x = if samples.len() <= 1 {
            left
        } else {
            left + width * index as f32 / (samples.len() - 1) as f32
        };
        Vector2 {
            X: x,
            Y: bottom - height * f32::from(samples[index]) / 100.0,
        }
    };
    unsafe {
        let line = factory.CreatePathGeometry()?;
        let area = factory.CreatePathGeometry()?;
        let line_sink = line.Open()?;
        let area_sink = area.Open()?;
        match samples.len() {
            0 => {}
            1 => {
                let y = point(0).Y;
                line_sink.BeginFigure(Vector2 { X: left, Y: y }, D2D1_FIGURE_BEGIN_HOLLOW);
                line_sink.AddLine(Vector2 { X: right, Y: y });
                line_sink.EndFigure(D2D1_FIGURE_END_OPEN);
                area_sink.BeginFigure(Vector2 { X: left, Y: bottom }, D2D1_FIGURE_BEGIN_FILLED);
                area_sink.AddLine(Vector2 { X: left, Y: y });
                area_sink.AddLine(Vector2 { X: right, Y: y });
                area_sink.AddLine(Vector2 { X: right, Y: bottom });
                area_sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
            _ => {
                line_sink.BeginFigure(point(0), D2D1_FIGURE_BEGIN_HOLLOW);
                area_sink.BeginFigure(Vector2 { X: left, Y: bottom }, D2D1_FIGURE_BEGIN_FILLED);
                for index in 0..samples.len() {
                    let point = point(index);
                    area_sink.AddLine(point);
                    if index > 0 {
                        line_sink.AddLine(point);
                    }
                }
                line_sink.EndFigure(D2D1_FIGURE_END_OPEN);
                area_sink.AddLine(Vector2 { X: right, Y: bottom });
                area_sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
        }
        line_sink.Close()?;
        area_sink.Close()?;
        Ok((line, area))
    }
}

/// A graph's accent line and soft fill.
fn draw_graph(
    target: &mut Target,
    palette: &Palette,
    line: &ID2D1PathGeometry,
    area: &ID2D1PathGeometry,
    scale: f32,
    fill: f32,
    stroke: f32,
) {
    unsafe {
        target.brush.SetColor(&D2D1_COLOR_F {
            a: fill,
            ..palette.accent
        });
        target.rt.FillGeometry(area, &target.brush, None);
        target.brush.SetColor(&D2D1_COLOR_F {
            a: stroke,
            ..palette.accent
        });
        target.rt.DrawGeometry(line, &target.brush, 1.5 * scale, None);
    }
}

/// Draws a card's graph, keeping its geometry between frames.
#[allow(clippy::too_many_arguments)]
fn draw_graph_cached(
    target: &mut Target,
    palette: &Palette,
    id: (crate::plugins::SectionKey, u8),
    revision: crate::plugins::Revision,
    graph: &wisp_plugin_api::Graph,
    bounds: D2D_RECT_F,
    scale: f32,
    fill: f32,
    stroke: f32,
    fade: f32,
) -> Result<()> {
    let edges = [bounds.left, bounds.top, bounds.right, bounds.bottom];
    let stale = target
        .card_graphs
        .get(&id)
        .is_none_or(|cached| cached.revision != revision || cached.bounds != edges || cached.scale != scale);
    if stale {
        let (line, area) = graph_geometry(&target.factory, graph, bounds)?;
        target.card_graphs.insert(
            id,
            CardGraph {
                revision,
                bounds: edges,
                scale,
                line,
                area,
            },
        );
    }
    let Target {
        rt, brush, card_graphs, ..
    } = target;
    let cached = &card_graphs[&id];
    unsafe {
        brush.SetColor(&D2D1_COLOR_F {
            a: fill * fade,
            ..palette.accent
        });
        rt.FillGeometry(&cached.area, &*brush, None);
        brush.SetColor(&D2D1_COLOR_F {
            a: stroke * fade,
            ..palette.accent
        });
        rt.DrawGeometry(&cached.line, &*brush, 1.5 * scale, None);
    }
    Ok(())
}

/// A plugin's card: its image, then a title over a quieter second line. Down
/// a side only the image fits. While a swipe drags it, the card follows the
/// pointer inside its slot and fades, uncovering the glyph behind it.
#[allow(clippy::too_many_arguments)]
fn draw_plugin_card(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    id: crate::plugins::SectionKey,
    view: &crate::plugins::View,
    card: &wisp_plugin_api::Card,
    left: f32,
    right: f32,
) -> Result<()> {
    if card.layout == wisp_plugin_api::CardLayout::Compact {
        return draw_compact_card(target, formats, frame, id, view, card, left, right);
    }
    let vertical = frame.edge.vertical();
    let look = swipe_look(frame, id);
    let slide = Slide {
        offset: look.offset,
        fade: look.cover,
        vertical,
    };
    if look.offset == 0.0 {
        return draw_full_card(target, formats, frame, id, view, card, left, right, slide);
    }
    // Keep the moving content and its glyph inside the card's slot.
    let slot = rect(left, 0.0, right, super::logic::height(frame.layout_scale));
    unsafe {
        target.rt.PushAxisAlignedClip(&slot, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
    let drawn = draw_full_swipe(target, formats, frame, id, view, card, left, right, look);
    unsafe { target.rt.PopAxisAlignedClip() };
    drawn
}

/// Draws a swiped full card's glyph, then its content in motion.
#[allow(clippy::too_many_arguments)]
fn draw_full_swipe(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    id: crate::plugins::SectionKey,
    view: &crate::plugins::View,
    card: &wisp_plugin_api::Card,
    left: f32,
    right: f32,
    look: super::swipe::Look,
) -> Result<()> {
    let vertical = frame.edge.vertical();
    if let Some(skip) = card
        .swipe
        .as_ref()
        .and_then(|actions| super::swipe::skip(look.offset, vertical, actions))
    {
        let kind = card.swipe.map(|swipe| swipe.kind).unwrap_or_default();
        let area = swipe_glyph_area(frame, left, right, look.offset);
        draw_swipe_glyph(target, formats, frame, id, kind, skip, area, look.glyph)?;
    }
    draw_full_card(
        target,
        formats,
        frame,
        id,
        view,
        card,
        left,
        right,
        Slide {
            offset: look.offset,
            fade: look.cover,
            vertical,
        },
    )
}

/// The look of a card's swipe, or rest when another part is being dragged.
fn swipe_look(frame: &Frame, id: crate::plugins::SectionKey) -> super::swipe::Look {
    let offset = frame
        .swipe
        .filter(|(key, _)| *key == id)
        .map_or(0.0, |(_, offset)| offset);
    super::swipe::look(offset, frame.app_icon_size)
}

/// Starts drawing a lifted item: a soft shadow under `area`, then its scale
/// around the area's centre. Returns the transform to restore.
fn begin_lift(target: &mut Target, frame: &Frame, level: f32, area: D2D_RECT_F) -> Option<Matrix3x2> {
    if level <= 0.0 {
        return None;
    }
    let mut base = Matrix3x2::identity();
    unsafe { target.rt.GetTransform(&mut base) };
    let center = Vector2 {
        X: (area.left + area.right) / 2.0,
        Y: (area.top + area.bottom) / 2.0,
    };
    let scale = super::swipe::lift_scale(level);
    unsafe {
        target.rt.SetTransform(
            &(Matrix3x2::translation(-center.X, -center.Y)
                * Matrix3x2::scale(scale, scale)
                * Matrix3x2::translation(center.X, center.Y)
                * base),
        );
    }
    draw_lift_shadow(target, frame, area, level);
    Some(base)
}

/// Restores the transform after [`begin_lift`].
fn end_lift(target: &mut Target, base: Option<Matrix3x2>) {
    if let Some(base) = base {
        unsafe { target.rt.SetTransform(&base) };
    }
}

/// The shape a lifted card's shadow follows.
fn lift_area(frame: &Frame, left: f32, right: f32, compact: bool) -> D2D_RECT_F {
    let scale = frame.layout_scale;
    let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * scale;
    let center = (left + right) / 2.0;
    if compact {
        let side = frame.app_icon_size;
        let top = ICON_CENTER_Y * scale - side / 2.0;
        rect(center - side / 2.0, top, center + side / 2.0, top + side)
    } else if frame.edge.vertical() {
        let art = ART * scale;
        rect(
            center - art / 2.0,
            middle - art / 2.0,
            center + art / 2.0,
            middle + art / 2.0,
        )
    } else {
        rect(
            left + ART_INSET * scale,
            TILE_TOP * scale,
            right - 6.0 * scale,
            TILE_BOTTOM * scale,
        )
    }
}

/// A soft shadow under a lifted card: two quiet rounded layers, no allocation.
fn draw_lift_shadow(target: &mut Target, frame: &Frame, area: D2D_RECT_F, level: f32) {
    let scale = frame.layout_scale;
    let drop = 2.0 * scale;
    for (spread, alpha) in [(4.0, 0.10), (1.5, 0.16)] {
        let spread = spread * scale;
        let shadow = rect(
            area.left - spread,
            area.top + drop - spread / 2.0,
            area.right + spread,
            area.bottom + drop + spread,
        );
        unsafe {
            target.brush.SetColor(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: alpha * level,
            });
            target
                .rt
                .FillRoundedRectangle(&rounded(shadow, 6.0 * scale + spread), &target.brush);
        }
    }
}

/// A dragged card's content: how far it has moved along the row and how much
/// it has faded.
#[derive(Clone, Copy)]
struct Slide {
    offset: f32,
    fade: f32,
    vertical: bool,
}

impl Slide {
    fn rect(self, area: D2D_RECT_F) -> D2D_RECT_F {
        translate_along(area, self.offset, self.vertical)
    }

    fn alpha(self, alpha: f32) -> f32 {
        alpha * self.fade
    }
}

/// Draws a card's image and text, moved and faded by `slide`.
#[allow(clippy::too_many_arguments)]
fn draw_full_card(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    id: crate::plugins::SectionKey,
    view: &crate::plugins::View,
    card: &wisp_plugin_api::Card,
    left: f32,
    right: f32,
    slide: Slide,
) -> Result<()> {
    let scale = frame.layout_scale;
    let p = frame.palette;
    let side = ART * scale;
    let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * scale;
    let x = if frame.edge.vertical() {
        frame.snap((left + right) / 2.0 - side / 2.0)
    } else {
        frame.snap(left + ART_INSET * scale)
    };
    let y = frame.snap(middle - side / 2.0);
    let area = slide.rect(rect(x, y, x + side, y + side));
    let corner = rounded(area, 6.0 * scale);
    // A card with no image at all is text-only along a horizontal dock.
    let text_only = card_text_only(card);
    if !(text_only && !frame.edge.vertical()) {
        if let Some(art) = &card.art {
            let brush = art_brush(target, id, view.revision, art)?.clone();
            let zoom = side / art.side() as f32;
            unsafe {
                brush.SetTransform(&(Matrix3x2::scale(zoom, zoom) * Matrix3x2::translation(area.left, area.top)));
                brush.SetOpacity(slide.fade);
                target.rt.FillRoundedRectangle(&corner, &brush);
                brush.SetOpacity(1.0);
            }
        } else {
            // No image: the app's icon on a quiet tile, or a note.
            unsafe {
                target.brush.SetColor(&D2D1_COLOR_F {
                    a: slide.alpha(0.08),
                    ..p.text
                });
                target.rt.FillRoundedRectangle(&corner, &target.brush);
            }
            use wisp_plugin_api::Icon;
            let fallback = if text_only {
                Icon::Note
            } else {
                card.app.clone().map_or(Icon::Music, Icon::App)
            };
            draw_plugin_icon(
                target,
                formats,
                frame,
                id,
                card.icon.as_ref().unwrap_or(&fallback),
                area,
                slide.fade,
            )?;
        }
    }
    if frame.edge.vertical() {
        return Ok(());
    }
    let (start, end) = if text_only {
        text_only_span(left, right, scale)
    } else {
        (x + side + 9.0 * scale, right - 6.0 * scale)
    };
    if let Some(graph) = &card.graph {
        // Keep the geometry at rest and move the whole drawing, so a drag does
        // not rebuild the cached path every frame.
        let bounds = rect(start, y + scale, end, y + side - scale);
        let mut base = Matrix3x2::identity();
        let moved = slide.offset != 0.0;
        if moved {
            unsafe {
                target.rt.GetTransform(&mut base);
                target
                    .rt
                    .SetTransform(&(Matrix3x2::translation(slide.offset, 0.0) * base));
            }
        }
        let drawn = draw_graph_cached(
            target,
            p,
            (id, 0),
            view.revision,
            graph,
            bounds,
            scale,
            0.12,
            0.45,
            slide.fade,
        );
        if moved {
            unsafe { target.rt.SetTransform(&base) };
        }
        drawn?;
    }
    let (start, end) = (start + slide.offset, end + slide.offset);
    let (rt, brush) = (&target.rt, &target.brush);
    unsafe {
        brush.SetColor(&D2D1_COLOR_F {
            a: slide.alpha(p.text.a),
            ..p.text
        })
    };
    match &card.subtitle {
        Some(subtitle) => {
            text(
                rt,
                brush,
                &formats.plugin_title,
                card.title.as_str(),
                rect(start, y - 2.0 * scale, end, middle + 1.0 * scale),
            );
            unsafe {
                brush.SetColor(&D2D1_COLOR_F {
                    a: slide.alpha(p.subtext.a),
                    ..p.subtext
                })
            };
            text(
                rt,
                brush,
                &formats.plugin_subtitle,
                subtitle.as_str(),
                rect(start, middle, end, y + side + 2.0 * scale),
            );
        }
        None => text(
            rt,
            brush,
            &formats.plugin_title,
            card.title.as_str(),
            rect(start, y, end, y + side),
        ),
    }
    Ok(())
}

/// A swipe glyph's box: the side of the card the content uncovers, on the dock's
/// row.
fn swipe_glyph_area(frame: &Frame, left: f32, right: f32, offset: f32) -> D2D_RECT_F {
    let scale = frame.layout_scale;
    let half = 12.0 * scale;
    let inset = 4.0 * scale;
    if frame.edge.vertical() {
        let cross = (left + right) / 2.0;
        let along = if offset > 0.0 {
            half + inset
        } else {
            super::logic::height(scale) - half - inset
        };
        rect(cross - half, along - half, cross + half, along + half)
    } else {
        let x = if offset > 0.0 {
            left + half + inset
        } else {
            right - half - inset
        };
        let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * scale;
        rect(x - half, middle - half, x + half, middle + half)
    }
}

/// Draws the glyph a swipe reveals: a track icon or an item chevron.
#[allow(clippy::too_many_arguments)]
fn draw_swipe_glyph(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    id: crate::plugins::SectionKey,
    kind: wisp_plugin_api::SwipeKind,
    skip: super::swipe::Skip,
    area: D2D_RECT_F,
    opacity: f32,
) -> Result<()> {
    use wisp_plugin_api::{Icon, SwipeKind};
    if kind == SwipeKind::Items {
        let glyph = super::swipe::chevron(skip, frame.edge.vertical());
        unsafe {
            target.brush.SetColor(&D2D1_COLOR_F {
                a: frame.palette.icon.a * opacity,
                ..frame.palette.icon
            })
        };
        text(&target.rt, &target.brush, &formats.chevron, glyph, area);
        return Ok(());
    }
    let icon = match skip {
        super::swipe::Skip::Previous => Icon::Previous,
        super::swipe::Skip::Next => Icon::Next,
    };
    draw_plugin_icon(target, formats, frame, id, &icon, area, opacity)
}

/// An app-icon-sized card: art, or the app or fallback icon on a quiet tile,
/// with a running dot underneath while the card's indicator is on. While a
/// swipe drags it, the cover follows the pointer inside its slot and fades,
/// uncovering the Previous or Next glyph behind it.
#[allow(clippy::too_many_arguments)]
fn draw_compact_card(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    id: crate::plugins::SectionKey,
    view: &crate::plugins::View,
    card: &wisp_plugin_api::Card,
    left: f32,
    right: f32,
) -> Result<()> {
    let scale = frame.layout_scale;
    let side = frame.app_icon_size;
    let center = (left + right) / 2.0;
    let top = ICON_CENTER_Y * scale - side / 2.0;
    let area = frame.snap_rect(center - side / 2.0, top, center + side / 2.0, top + side);
    let vertical = frame.edge.vertical();
    let look = swipe_look(frame, id);
    if let Some(skip) = card
        .swipe
        .as_ref()
        .and_then(|actions| super::swipe::skip(look.offset, vertical, actions))
    {
        // The glyph emerges from the side the cover uncovers.
        let peek = translate_along(area, -look.offset * 0.5, vertical);
        unsafe {
            target.rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        let kind = card.swipe.map(|swipe| swipe.kind).unwrap_or_default();
        let drawn = draw_swipe_glyph(target, formats, frame, id, kind, skip, peek, look.glyph);
        unsafe { target.rt.PopAxisAlignedClip() };
        drawn?;
    }
    let cover = translate_along(area, look.offset, vertical);
    if let Some(art) = &card.art {
        draw_compact_art(target, id, view.revision, art, area, cover, look.cover)?;
    } else {
        let clipped = look.offset != 0.0;
        unsafe {
            if clipped {
                target.rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            target.brush.SetColor(&D2D1_COLOR_F {
                a: 0.08 * look.cover,
                ..frame.palette.text
            });
            target
                .rt
                .FillRoundedRectangle(&rounded(cover, compact_radius(area)), &target.brush);
        }
        use wisp_plugin_api::Icon;
        let text_only = card_text_only(card);
        let fallback = if text_only {
            Icon::Note
        } else {
            card.app.clone().map_or(Icon::Music, Icon::App)
        };
        let drawn = draw_plugin_icon(
            target,
            formats,
            frame,
            id,
            card.icon.as_ref().unwrap_or(&fallback),
            cover,
            look.cover,
        );
        unsafe {
            if clipped {
                target.rt.PopAxisAlignedClip();
            }
        }
        drawn?;
    }
    if card.indicator {
        let half = 1.5 * scale;
        unsafe {
            target.brush.SetColor(&frame.palette.indicator);
            target.rt.FillRoundedRectangle(
                &rounded(
                    frame.snap_rect(
                        center - half,
                        INDICATOR_TOP * scale,
                        center + half,
                        (INDICATOR_TOP + 3.0) * scale,
                    ),
                    1.5 * scale,
                ),
                &target.brush,
            );
        }
    }
    Ok(())
}

/// Moves a rect along the dock's row: across for a bottom dock, down a side.
fn translate_along(area: D2D_RECT_F, delta: f32, vertical: bool) -> D2D_RECT_F {
    if vertical {
        rect(area.left, area.top + delta, area.right, area.bottom + delta)
    } else {
        rect(area.left + delta, area.top, area.right + delta, area.bottom)
    }
}

/// The corner of a compact card, in proportion to its side like an app icon's.
fn compact_radius(area: D2D_RECT_F) -> f32 {
    (area.right - area.left) * 0.2
}

/// Draws compact card art with cubic filtering inside a cached rounded mask.
/// The mask stays at the card's rest area, so a dragged cover reuses it.
fn draw_compact_art(
    target: &mut Target,
    id: crate::plugins::SectionKey,
    revision: crate::plugins::Revision,
    art: &wisp_plugin_api::Art,
    area: D2D_RECT_F,
    cover: D2D_RECT_F,
    opacity: f32,
) -> Result<()> {
    let edges = [area.left, area.top, area.right, area.bottom];
    if target
        .compact_art
        .get(&id)
        .is_none_or(|cached| cached.revision != revision)
    {
        let bitmap = art_bitmap(&target.rt, art)?;
        let geometry: ID2D1Geometry = unsafe {
            target
                .factory
                .CreateRoundedRectangleGeometry(&rounded(area, compact_radius(area)))?
                .into()
        };
        target.compact_art.insert(
            id,
            CompactArt {
                revision,
                bitmap,
                bounds: edges,
                geometry,
            },
        );
    } else if target.compact_art[&id].bounds != edges {
        let geometry: ID2D1Geometry = unsafe {
            target
                .factory
                .CreateRoundedRectangleGeometry(&rounded(area, compact_radius(area)))?
                .into()
        };
        let cached = target.compact_art.get_mut(&id).unwrap();
        cached.bounds = edges;
        cached.geometry = geometry;
    }
    let Target { rt, compact_art, .. } = target;
    let cached = &compact_art[&id];
    unsafe {
        rt.PushLayer(
            &D2D1_LAYER_PARAMETERS {
                contentBounds: area,
                geometricMask: std::mem::ManuallyDrop::new(Some(cached.geometry.clone())),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            },
            None,
        );
        crate::render::draw_icon(rt, &cached.bitmap, &cover, opacity);
        rt.PopLayer();
    }
    Ok(())
}

/// A card's image size, in DIPs, and its gap from the card's start.
const ART: f32 = 32.0;
const ART_INSET: f32 = 5.0;

/// Whether a card has nothing to draw in its image slot.
fn card_text_only(card: &wisp_plugin_api::Card) -> bool {
    card.art.is_none() && card.icon.is_none() && card.app.is_none()
}

/// The text run of an image-less card: the card's padding on both sides.
fn text_only_span(left: f32, right: f32, scale: f32) -> (f32, f32) {
    (left + ART_INSET * scale, right - ART_INSET * scale)
}

/// The card image's brush, rebuilt when its view changes.
fn art_brush<'a>(
    target: &'a mut Target,
    id: crate::plugins::SectionKey,
    revision: crate::plugins::Revision,
    art: &wisp_plugin_api::Art,
) -> Result<&'a ID2D1BitmapBrush> {
    if target.art.get(&id).is_none_or(|(old, _)| *old != revision) {
        let bitmap = art_bitmap(&target.rt, art)?;
        let brush = unsafe {
            target.rt.CreateBitmapBrush(
                &bitmap,
                Some(&D2D1_BITMAP_BRUSH_PROPERTIES {
                    extendModeX: D2D1_EXTEND_MODE_CLAMP,
                    extendModeY: D2D1_EXTEND_MODE_CLAMP,
                    interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                }),
                None,
            )?
        };
        target.art.insert(id, (revision, brush));
    }
    Ok(&target.art[&id].1)
}

/// A card image as a bitmap in premultiplied BGRA.
fn art_bitmap(rt: &ID2D1HwndRenderTarget, art: &wisp_plugin_api::Art) -> Result<ID2D1Bitmap> {
    let side = art.side() as u32;
    let bgra: Vec<u8> = art
        .rgb()
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|&[r, g, b]| [b, g, r, 255])
        .collect();
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: side,
                height: side,
            },
            Some(bgra.as_ptr().cast()),
            side * 4,
            &D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            },
        )
    }
}

/// A separator, the status matrix and the two-line clock.
fn draw_status(target: &mut Target, formats: &Formats, frame: &Frame) -> Result<()> {
    let Frame {
        palette: p,
        hover_part,
        hover_part_level,
        ..
    } = frame;
    target.tray.retain(|key, _| {
        frame.tray.iter().any(|shown| shown.icon.key() == *key)
            || frame.tray_exits.iter().any(|exit| exit.shown.icon.key() == *key)
    });
    let mut base_transform = Matrix3x2::identity();
    if frame.edge.vertical() {
        unsafe { target.rt.GetTransform(&mut base_transform) };
    }
    let mut previous: Option<logic::Section> = None;
    let mut seen: f32 = 0.0;
    let mut divide = |section, left: f32, opacity: f32| {
        use logic::Section::Icon;
        if previous.is_some() && !matches!((previous, section), (Some(Icon(_)), Icon(_))) {
            let x = left - logic::separator_width(frame.layout_scale) / 2.0;
            separator(target, frame, x, opacity.min(seen));
        }
        previous = Some(section);
        seen = seen.max(opacity);
    };
    if let Some(shown) = frame.layout.shown {
        for block in &shown.blocks {
            divide(block.key, block.left, block.opacity);
        }
    } else {
        for (section, left, _) in frame.layout.sections(frame.layout_scale) {
            divide(section, left, 1.0);
        }
    }
    let scale = frame.layout_scale;
    let hovered_icons = frame.layout.hovered_icon_span(*hover_part, scale);
    if let Some((start, end)) = hovered_icons {
        let mut color = p.row_selected;
        color.a *= hover_part_level.value(frame.now);
        if frame.edge.vertical() {
            let inset = TILE_TOP * scale;
            let side = frame.layout.cross(scale);
            tile_span(
                target,
                frame,
                (inset, start + inset),
                (side - inset, end - inset),
                &color,
            );
        } else {
            tile(target, frame, start + 2.0 * scale, end - 2.0 * scale, &color);
        }
    }
    for part in frame.layout.parts() {
        let block = frame
            .layout
            .shown
            .and_then(|shown| shown.block(part.section()))
            .copied()
            .filter(|block| block.opacity < 1.0 || block.resizing);
        let opacity = block.map_or(1.0, |block| block.opacity);
        // A changed card fades over the one it replaces.
        let fade = match part {
            Part::Plugin(id, 0) => frame.card_fades.iter().find(|fade| fade.id == id),
            _ => None,
        };
        let level = fade.map_or(1.0, |fade| fade.level.value(frame.now));
        let mut draw = |old, opacity: f32| -> Result<()> {
            let layer = begin_fade(target, frame, base_transform, block, opacity);
            let drawn = draw_part(target, formats, frame, part, old, base_transform, hovered_icons);
            end_fade(target, layer);
            drawn
        };
        if let Some(fade) = fade.filter(|_| level < 1.0) {
            draw(Some(&fade.view), (1.0 - level) * opacity)?;
        }
        draw(None, level * opacity)?;
    }
    for leaving in frame.leaving {
        let section = logic::Section::Plugin(leaving.slots.id);
        let Some(block) = frame.layout.shown.and_then(|shown| shown.block(section)) else {
            continue;
        };
        // Laid out alone, then moved to where its place is closing.
        let (order, slots) = ([section], [leaving.slots]);
        let alone = Frame {
            layout: logic::RowLayout {
                order: &order,
                plugins: &slots,
                plugin_budget: f32::INFINITY,
                ..frame.layout
            },
            hover_part: None,
            ..*frame
        };
        for part in (0..leaving.slots.parts).map(|index| Part::Plugin(leaving.slots.id, index)) {
            let layer = begin_fade(target, &alone, base_transform, Some(*block), block.opacity);
            let drawn = draw_part(target, formats, &alone, part, Some(&leaving.view), base_transform, None);
            end_fade(target, layer);
            drawn?;
        }
    }
    if let Some((shown, row)) = frame.layout.shown.zip(frame.left_row) {
        for block in &shown.blocks {
            let builtin = !matches!(
                block.key,
                logic::Section::Plugin(_) | logic::Section::Apps | logic::Section::Launcher
            );
            if !builtin || (frame.layout.sections(scale)).any(|(section, ..)| section == block.key) {
                continue;
            }
            let order = [block.key];
            let alone = Frame {
                layout: logic::RowLayout {
                    order: &order,
                    shown: Some(shown),
                    ..row
                },
                hover_part: None,
                ..*frame
            };
            for part in alone.layout.parts().filter(|part| part.section() == block.key) {
                let layer = begin_fade(target, &alone, base_transform, Some(*block), block.opacity);
                let drawn = draw_part(target, formats, &alone, part, None, base_transform, None);
                end_fade(target, layer);
                drawn?;
            }
        }
    }
    if let Some(base) = frame.layout.section_left(logic::Section::Tray, frame.layout_scale) {
        let chevron = frame.layout.tray.map_or(0.0, |tray| tray.chevron_width(frame.edge));
        let tray_width = Part::Tray(0).width(frame.edge);
        for exit in frame.tray_exits {
            let Some(inline) = exit.motion.inline else { continue };
            let (position, opacity, _) = inline.value(frame.now);
            let along = base + (chevron + (position + 0.5) * tray_width) * frame.layout_scale;
            let mut x = along;
            if frame.edge.vertical() {
                let cross = frame.layout.cross(frame.layout_scale) / 2.0;
                // `along` is the icon's centre here, so it runs no further.
                unsafe {
                    target
                        .rt
                        .SetTransform(&frame.compact(base_transform, 0.0, along, 0.0, cross))
                };
                x = 0.0;
            }
            tray_icon(
                target,
                frame.dpi,
                &exit.shown,
                x,
                (TILE_TOP + TILE_BOTTOM) / 2.0 * frame.layout_scale,
                opacity,
                1.0,
            )?;
        }
    }
    if frame.edge.vertical() {
        unsafe { target.rt.SetTransform(&base_transform) };
    }
    Ok(())
}

/// Starts drawing at `opacity`, kept inside `block`'s place while that opens
/// or closes. Returns what `end_fade` takes away again.
fn begin_fade(
    target: &Target,
    frame: &Frame,
    base: Matrix3x2,
    block: Option<super::glide::Block>,
    opacity: f32,
) -> Fade {
    if block.is_none() && opacity >= 1.0 {
        return Fade::None;
    }
    const FAR: f32 = 1e5;
    let (start, end) = block.map_or((-FAR, FAR), |block| (block.left, block.left + block.width));
    let area = if frame.edge.vertical() {
        rect(-FAR, start, FAR, end)
    } else {
        rect(start, -FAR, end, FAR)
    };
    unsafe {
        if frame.edge.vertical() {
            target.rt.SetTransform(&base);
        }
        if opacity >= 1.0 {
            target.rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            return Fade::Clip;
        }
        target.rt.PushLayer(
            &D2D1_LAYER_PARAMETERS {
                contentBounds: area,
                geometricMask: std::mem::ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            },
            None,
        );
    }
    Fade::Layer
}

enum Fade {
    None,
    Clip,
    Layer,
}

fn end_fade(target: &Target, fade: Fade) {
    match fade {
        Fade::None => {}
        Fade::Clip => unsafe { target.rt.PopAxisAlignedClip() },
        Fade::Layer => unsafe { target.rt.PopLayer() },
    }
}

/// Draws one part of the row: `old` instead of a plugin's current view.
fn draw_part(
    target: &mut Target,
    formats: &Formats,
    frame: &Frame,
    part: Part,
    old: Option<&crate::plugins::View>,
    base_transform: Matrix3x2,
    hovered_icons: Option<(f32, f32)>,
) -> Result<()> {
    let Frame {
        palette: p,
        status,
        hover_part,
        hover_part_level,
        ..
    } = frame;
    let Some(left) = frame.layout.part_left(part, frame.layout_scale) else {
        return Ok(());
    };
    let tray_icon_at = if let Part::Tray(index) = part {
        frame.inline.get(index).and_then(|&i| frame.tray.get(i)).map(|shown| {
            let transition = frame
                .tray_motion
                .get(&shown.icon.key())
                .and_then(|motion| motion.inline);
            (
                shown,
                motion::inline_slot(left, index, frame.edge, frame.layout_scale, transition, frame.now),
            )
        })
    } else {
        None
    };
    let (along, opacity) = tray_icon_at.map_or((left, 1.0), |(_, position)| position);
    let part_width = frame.layout.part_width(part, frame.layout_scale);
    let left = along;
    let right = left + part_width;
    let lift = frame.lift_part(part);
    // Down a side the chevron and tray icons keep their compact run, so
    // their highlight is only as tall as that run.
    let compact = frame.edge.vertical() && matches!(part, Part::Chevron | Part::Tray(_));
    let run = if compact {
        frame.layout.part_along(part, frame.layout_scale)
    } else {
        0.0
    };
    if frame.edge.vertical() {
        let cross = frame.layout.cross_left(part_width, frame.layout_scale);
        let transform = if compact {
            frame.compact(base_transform, left, along, run, cross)
        } else {
            frame.band(base_transform, along, cross)
        };
        unsafe { target.rt.SetTransform(&transform) };
    }
    let highlight = |color: &D2D1_COLOR_F| {
        let (left, right) = (left + 2.0 * frame.layout_scale, right - 2.0 * frame.layout_scale);
        if compact {
            let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * frame.layout_scale;
            let half = run / 2.0 - 2.0 * frame.layout_scale;
            tile_span(target, frame, (left, middle - half), (right, middle + half), color);
        } else {
            tile(target, frame, left, right, color);
        }
    };
    let open_chevron = part == Part::Chevron && frame.flyout_open;
    let part_level = hover_part_level.value(frame.now);
    if !matches!(part, Part::Icon(_))
        && *hover_part == Some(part)
        && part_level > 0.0
        && !(open_chevron && frame.edge.vertical())
    {
        let mut color = p.row_selected;
        color.a *= part_level * opacity;
        highlight(&color);
    }
    if open_chevron {
        highlight(&p.row_selected);
    }
    match part {
        Part::Chevron => {
            let area = rect(
                left,
                TILE_TOP * frame.layout_scale,
                right,
                TILE_BOTTOM * frame.layout_scale,
            );
            let lifted = begin_lift(target, frame, lift, area);
            unsafe { target.brush.SetColor(&p.icon) };
            let glyph = chevron_glyph(frame.flyout_open, frame.edge);
            text(&target.rt, &target.brush, &formats.chevron, glyph, area);
            end_lift(target, lifted);
            return Ok(());
        }
        Part::Tray(_) => {
            if let Some((shown, _)) = tray_icon_at {
                let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * frame.layout_scale;
                let area = rect(
                    left,
                    TILE_TOP * frame.layout_scale,
                    right,
                    TILE_BOTTOM * frame.layout_scale,
                );
                let lifted = begin_lift(target, frame, lift, area);
                tray_icon(target, frame.dpi, shown, (left + right) / 2.0, middle, opacity, 1.0)?;
                end_lift(target, lifted);
            }
            return Ok(());
        }
        Part::Plugin(id, index) => {
            let Some(view) = old.or_else(|| frame.plugins.view(id)) else {
                return Ok(());
            };
            let rt: ID2D1RenderTarget = (*target.rt).clone();
            crate::draw_guard::section(&rt, id, view.revision, || {
                let card_compact = index == 0
                    && view
                        .body
                        .card
                        .as_ref()
                        .is_some_and(|card| card.layout == wisp_plugin_api::CardLayout::Compact);
                let area = if index == 0 && view.body.card.is_some() {
                    lift_area(frame, left, right, card_compact)
                } else {
                    rect(
                        left,
                        TILE_TOP * frame.layout_scale,
                        right,
                        TILE_BOTTOM * frame.layout_scale,
                    )
                };
                let lifted = begin_lift(target, frame, lift, area);
                if frame.plugins.attention(id) {
                    tile(target, frame, left, right, &attention_tile_color(p, 1.0, 1.0));
                }
                let card = usize::from(view.body.card.is_some());
                match (&view.body.card, usize::from(index)) {
                    (Some(card), 0) => draw_plugin_card(target, formats, frame, id, view, card, left, right)?,
                    (_, index) => {
                        if let Some(button) = view.body.buttons().get(index - card) {
                            draw_plugin_button(
                                target,
                                formats,
                                frame,
                                id,
                                index as u8,
                                view.revision,
                                button,
                                (left, right),
                            )?;
                        }
                    }
                }
                let button_badge = index
                    .checked_sub(card as u8)
                    .and_then(|button| view.body.buttons().get(usize::from(button)))
                    .and_then(|button| button.badge);
                let badge = button_badge.or_else(|| (index == 0).then_some(view.body.badge).flatten());
                if let Some(badge) = badge {
                    let scale = frame.layout_scale;
                    let middle = (TILE_TOP + TILE_BOTTOM) / 2.0 * scale;
                    let compact = index == 0
                        && view
                            .body
                            .card
                            .as_ref()
                            .is_some_and(|card| card.layout == wisp_plugin_api::CardLayout::Compact);
                    let (right, top) = if compact {
                        let side = frame.app_icon_size;
                        let center = (left + right) / 2.0;
                        (
                            frame.snap(center + side / 2.0),
                            frame.snap(ICON_CENTER_Y * scale - side / 2.0),
                        )
                    } else if index == 0 && view.body.card.is_some() {
                        let side = ART * scale;
                        let x = if frame.edge.vertical() {
                            frame.snap((left + right) / 2.0 - side / 2.0)
                        } else {
                            frame.snap(left + ART_INSET * scale)
                        };
                        (x + side, frame.snap(middle - side / 2.0))
                    } else {
                        let half = 9.0 * scale;
                        ((left + right) / 2.0 + half, middle - half)
                    };
                    draw_badge(target, formats, frame, badge, right, top)?;
                }
                end_lift(target, lifted);
                Ok(())
            });
            return Ok(());
        }
        _ => {}
    }
    let lifted = begin_lift(
        target,
        frame,
        lift,
        rect(
            left,
            TILE_TOP * frame.layout_scale,
            right,
            TILE_BOTTOM * frame.layout_scale,
        ),
    );
    let (rt, brush) = (&target.rt, &target.brush);
    let upper = rect(left, UPPER.0 * frame.layout_scale, right, UPPER.1 * frame.layout_scale);
    let lower = rect(left, LOWER.0 * frame.layout_scale, right, LOWER.1 * frame.layout_scale);
    // Levels live in the glyphs; numbers appear on hover, or when they need attention.
    let hovering = hovered_icons.is_some_and(|(start, end)| (start..end).contains(&left));
    let middle = rect(
        left,
        TILE_TOP * frame.layout_scale,
        right,
        TILE_BOTTOM * frame.layout_scale,
    );
    unsafe {
        match part {
            Part::Status | Part::Icon(_) => {
                let radios = frame.radios;
                let volume = status.volume.map_or("\u{E767}", |v| volume_glyph(v.percent, v.muted));
                let mut battery = [0u8; 4];
                let battery: &str = status
                    .battery
                    .map_or_else(|| battery_glyph(0, false), |b| battery_glyph(b.percent, b.charging))
                    .map_or("", |glyph| glyph.encode_utf8(&mut battery));
                let wifi = super::status::wifi_icon(radios.read, radios.wired, radios.wifi.as_ref());
                let bluetooth = super::status::bluetooth_icon(radios.read, radios.bluetooth.as_ref());
                let cells = [
                    (volume, status.volume.is_some(), false),
                    (
                        battery,
                        status.battery.is_some(),
                        status.battery.is_some_and(|b| b.percent <= 20 && !b.charging),
                    ),
                    // Until the first reading, the radios look present rather than missing.
                    (wifi.glyph, true, false),
                    (bluetooth.glyph, true, false),
                ];
                let group = match part {
                    Part::Icon(item) => logic::STATUS_ITEMS.map(|candidate| candidate == item),
                    _ => frame.layout.status.group,
                };
                for (item, mut x, y, size) in logic::status_cells(group, frame.edge) {
                    let own = matches!(part, Part::Icon(_));
                    if own {
                        x = ((right - left) / frame.layout_scale - size) / 2.0;
                    }
                    let i = item as usize;
                    // Exactly the stable upper/lower geometry, formats and colours.
                    if own && i < 2 {
                        let percent = if i == 0 {
                            status.volume.map(|v| v.percent)
                        } else {
                            status.battery.map(|b| b.percent)
                        };
                        if let Some(percent) = percent {
                            let low = cells[i].2;
                            let muted = i == 0 && status.volume.is_some_and(|v| v.muted);
                            let color = if low { &p.warning } else { &p.icon };
                            // Hover lifts the glyph and brings its label up;
                            // a low or muted icon always shows the label.
                            let shown = if low || muted {
                                1.0
                            } else if hovering {
                                part_level
                            } else {
                                0.0
                            };
                            let between = |a: D2D_RECT_F, b: D2D_RECT_F| D2D_RECT_F {
                                left: a.left,
                                top: a.top + (b.top - a.top) * shown,
                                right: a.right,
                                bottom: a.bottom + (b.bottom - a.bottom) * shown,
                            };
                            brush.SetColor(color);
                            text(rt, brush, &formats.glyph, cells[i].0, between(middle, upper));
                            if shown > 0.0 {
                                let percent = Short::new(format_args!("{percent}%"));
                                let value = if muted { "Muted" } else { percent.as_str() };
                                let mut label = *color;
                                label.a *= shown;
                                brush.SetColor(&label);
                                // A small rise as the label appears.
                                let rise = (1.0 - shown) * 2.0 * frame.layout_scale;
                                let at = D2D_RECT_F {
                                    top: lower.top + rise,
                                    bottom: lower.bottom + rise,
                                    ..lower
                                };
                                text(rt, brush, &formats.value, value, at);
                            }
                        }
                        continue;
                    }
                    let (glyph, present, low) = cells[i];
                    let full = size > logic::status_cell_size(frame.edge);
                    let detail = size / 20.0;
                    let scale = frame.layout_scale;
                    let mut color = if low { p.warning } else { p.icon };
                    let radio = match i {
                        2 => Some(wifi),
                        3 => Some(bluetooth),
                        _ => None,
                    };
                    let off = radio.is_some_and(|r| r.crossed);
                    if let Some(radio) = radio {
                        color.a *= radio.opacity;
                    } else if !present {
                        color.a *= 0.3;
                    }
                    let format = if own {
                        &formats.glyph
                    } else if full {
                        &formats.status_icon
                    } else {
                        &formats.matrix
                    };
                    let cell = rect(
                        left + x * scale,
                        y * scale,
                        left + (x + size) * scale,
                        (y + size) * scale,
                    );
                    if i == 2 && super::status::is_partial_wifi(glyph) {
                        // The full fan, faint, behind the bars the signal fills, as
                        // Windows draws it, so a weak signal keeps the icon's size.
                        brush.SetColor(&D2D1_COLOR_F {
                            a: color.a * 0.3,
                            ..color
                        });
                        text(rt, brush, format, "\u{E701}", cell);
                    }
                    brush.SetColor(&color);
                    text(rt, brush, format, glyph, cell);
                    {
                        if off {
                            use windows_numerics::Vector2;
                            rt.DrawLine(
                                Vector2 {
                                    X: left + (x + 4.0 * detail) * scale,
                                    Y: (y + 16.0 * detail) * scale,
                                },
                                Vector2 {
                                    X: left + (x + 16.0 * detail) * scale,
                                    Y: (y + 4.0 * detail) * scale,
                                },
                                brush,
                                scale,
                                None,
                            );
                        } else if i == 3 && bluetooth.badge {
                            text(
                                rt,
                                brush,
                                &formats.badge,
                                "\u{E73E}",
                                rect(
                                    left + (x + 12.0 * detail) * scale,
                                    (y + 12.0 * detail) * scale,
                                    left + (x + 20.0 * detail) * scale,
                                    (y + 20.0 * detail) * scale,
                                ),
                            );
                        }
                    }
                }
            }
            Part::Clock => {
                let face = frame.plugins.clock_face();
                if face.is_some_and(|face| face.attention) {
                    tile(target, frame, left, right, &attention_tile_color(p, 1.0, 1.0));
                }
                let clock_text = face.and_then(|face| face.text.as_ref());
                let time = clock_text.map_or(status.time.as_str(), wisp_plugin_api::Text::as_str);
                brush.SetColor(if clock_text.is_some() { &p.accent } else { &p.text });
                if frame.edge.vertical()
                    && let Some(side_time) = formats.side_time.get()
                {
                    // The side dock keeps only the time, centered in its thin band.
                    let area = rect(left, 14.0 * frame.layout_scale, right, 42.0 * frame.layout_scale);
                    text(rt, brush, side_time, time, area);
                } else {
                    text(rt, brush, &formats.time, time, upper);
                    if let Some(progress) = face.and_then(|face| face.progress) {
                        // A line under the countdown that shrinks to nothing.
                        let scale = frame.layout_scale;
                        let middle = (left + right) / 2.0;
                        let half = 23.0 * scale;
                        let thick = frame.snap(2.0 * scale).max(frame.hairline());
                        let top = frame.snap((lower.top + lower.bottom) / 2.0 - thick / 2.0);
                        let track = rect(frame.snap(middle - half), top, frame.snap(middle + half), top + thick);
                        brush.SetColor(&D2D1_COLOR_F { a: 0.16, ..p.text });
                        rt.FillRoundedRectangle(&rounded(track, thick / 2.0), brush);
                        let fraction = f32::from(progress) / f32::from(wisp_plugin_api::PROGRESS_STEPS);
                        let end = track.left + (track.right - track.left) * fraction;
                        brush.SetColor(&p.accent);
                        rt.FillRoundedRectangle(
                            &rounded(rect(track.left, track.top, end, track.bottom), thick / 2.0),
                            brush,
                        );
                    } else {
                        brush.SetColor(&p.subtext);
                        let caption = face
                            .and_then(|face| face.caption.as_ref())
                            .map_or(status.date.as_str(), wisp_plugin_api::Text::as_str);
                        text(rt, brush, &formats.value, caption, lower);
                    }
                }
            }
            Part::Chevron | Part::Tray(_) | Part::Plugin(..) => {}
        }
    }
    end_lift(target, lifted);
    Ok(())
}

fn attention_tile_color(palette: &Palette, pulse: f32, opacity: f32) -> D2D1_COLOR_F {
    let dark = palette.text.r > 0.5;
    D2D1_COLOR_F {
        a: ((if dark { 0.18 } else { 0.14 }) + 0.14 * pulse) * opacity,
        ..palette.warning
    }
}

#[cfg(test)]
mod own_width_tests {
    use super::*;

    #[test]
    fn a_full_width_leak_fills_the_bitmap_at_both_ends() {
        let white = [1.0, 1.0, 1.0, 0.4];
        let leak = crate::theme::Leak([white; crate::theme::LEAK_STRETCHES]);
        let (width, height, pixels) = leak_bitmap_pixels(logic::Edge::Bottom, &leak);
        assert_eq!(width as usize, crate::theme::LEAK_STRETCHES);
        assert_eq!(height as usize, LEAK_ROWS);
        assert_ne!(pixels[0], 0);
        assert!(pixels[..width as usize].iter().all(|&pixel| pixel == pixels[0]));
    }

    #[test]
    fn chevron_glyphs_match_taskbar_and_turn_on_side_edges() {
        use logic::Edge;
        assert_eq!(chevron_glyph(false, Edge::Bottom), "\u{E70E}");
        assert_eq!(chevron_glyph(true, Edge::Bottom), "\u{E70D}");
        assert_eq!(chevron_glyph(false, Edge::Left), "\u{E76C}");
        assert_eq!(chevron_glyph(true, Edge::Left), "\u{E76B}");
        assert_eq!(chevron_glyph(false, Edge::Right), "\u{E76B}");
        assert_eq!(chevron_glyph(true, Edge::Right), "\u{E76C}");
    }

    #[test]
    fn percentage_measurement_is_cached_and_fits_stable_slots() -> Result<()> {
        let mut renderer = Renderer::new()?;
        for scale in [0.75, 1.0, 1.25, 2.0] {
            let width = renderer.percent_width(scale)?;
            assert!(width > 17.0 && width + 4.0 <= 46.0);
            assert_eq!(renderer.percent_width(scale)?, width);
        }
        Ok(())
    }

    #[test]
    fn short_text_is_formatted_in_place_and_cut_at_a_whole_character() {
        assert_eq!(Short::new(format_args!("{}%", 100)).as_str(), "100%");
        // One lowercase letter can become two capitals.
        for (name, shown) in [("wisp", "W"), ("\u{E9}clair", "\u{C9}"), ("\u{DF}eta", "SS"), ("", "?")] {
            assert_eq!(initial(name).as_str(), shown);
        }
        // Twenty-four bytes of room: eight three-byte characters fill it, and
        // a two-byte one is left out when only one byte remains.
        let (euros, accents) = ("\u{20AC}".repeat(9), "\u{E9}".repeat(12));
        assert_eq!(Short::new(format_args!("{euros}")).as_str(), &euros[..24]);
        assert_eq!(
            Short::new(format_args!("a{accents}")).as_str(),
            format!("a{}", &accents[..22])
        );
    }

    #[test]
    fn battery_glyphs_run_from_empty_to_full_in_tenths() {
        assert_eq!(battery_glyph(0, false), Some('\u{EBA0}'));
        assert_eq!(battery_glyph(100, false), Some('\u{EBAA}'));
        assert_eq!(battery_glyph(250, true), Some('\u{EBB5}'));
        assert_eq!(battery_glyph(44, false), battery_glyph(40, false));
    }

    #[test]
    fn marquee_waits_at_each_end_and_ping_pongs() {
        let span = 96.0;
        let at = |ms| Duration::from_millis(ms);
        assert_eq!(marquee_offset(at(0), span), 0.0);
        assert!(!marquee_moving(at(0), span));
        assert_eq!(marquee_offset(at(700), span), 0.0);
        assert!(!marquee_moving(at(700), span));
        assert_eq!(marquee_offset(at(1400), span), 0.0);
        assert!(marquee_moving(at(1400), span));
        assert!((marquee_offset(at(2400), span) - 24.0).abs() < 0.01);
        assert!((marquee_offset(at(5400), span) - 96.0).abs() < 0.01);
        assert!(!marquee_moving(at(5400), span));
        assert_eq!(marquee_offset(at(6100), span), 96.0);
        assert!(!marquee_moving(at(6100), span));
        assert!((marquee_offset(at(7800), span) - 72.0).abs() < 0.01);
        assert!(marquee_moving(at(7800), span));
        assert_eq!(marquee_offset(at(10800), span), 0.0);
        assert!(!marquee_moving(at(10800), span));
        assert_eq!(marquee_offset(at(1000), 0.0), 0.0);
        assert!(!marquee_moving(at(1000), 0.0));
    }

    #[test]
    fn playback_times_and_live_timeline_are_clamped() {
        assert_eq!(playback_time(0).as_str(), "0:00");
        assert_eq!(playback_time(83_400).as_str(), "1:23");
        assert_eq!(playback_time(225_000).as_str(), "3:45");
        assert_eq!(playback_time(3_600_000).as_str(), "60:00");
        let elapsed = Duration::from_millis(2500);
        assert_eq!(timeline_position(83_400, 225_000, true, elapsed), 85_900);
        assert_eq!(timeline_position(83_400, 225_000, false, elapsed), 83_400);
        assert_eq!(timeline_position(224_000, 225_000, true, elapsed), 225_000);
        assert_eq!(timeline_position(10, 0, true, elapsed), 0);
    }

    #[test]
    fn an_image_less_card_is_text_only_and_uses_the_full_width() {
        use wisp_plugin_api::{Art, Card, Icon, Text};
        let mut card = Card {
            title: Text::new("Latest note").unwrap(),
            subtitle: Some(Text::new("2 min ago").unwrap()),
            app: None,
            art: None,
            icon: None,
            action: None,
            scroll: None,
            swipe: None,
            graph: None,
            layout: wisp_plugin_api::CardLayout::Full,
            indicator: false,
        };
        assert!(card_text_only(&card));
        // Full width: the same padding on both sides, at any scale.
        assert_eq!(text_only_span(10.0, 166.0, 1.0), (15.0, 161.0));
        assert_eq!(text_only_span(10.0, 166.0, 2.0), (20.0, 156.0));

        card.icon = Some(Icon::Note);
        assert!(!card_text_only(&card));
        card.icon = None;
        card.app = Some(Text::new("notepad").unwrap());
        assert!(!card_text_only(&card));
        card.app = None;
        card.art = Some(Art::new(1, &[0, 0, 0]).unwrap());
        assert!(!card_text_only(&card));
    }
}

#[cfg(test)]
mod shared_target_tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};

    /// A plugin's graph once made every frame of a morph fail to draw.
    #[test]
    fn shapes_draw_on_the_launchers_target() -> Result<()> {
        unsafe {
            // Never shown.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("Static"),
                None,
                WS_POPUP,
                0,
                0,
                64,
                64,
                None,
                None,
                None,
                None,
            )?;
            let launcher: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let rt = launcher.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    ..Default::default()
                },
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: D2D_SIZE_U { width: 64, height: 64 },
                    presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                },
            )?;

            let mut slot = None;
            let target = shared_target(&mut slot, &rt, &Palette::new(true, true))?;
            let shape = target
                .factory
                .CreateRoundedRectangleGeometry(&rounded(rect(4.0, 4.0, 60.0, 60.0), 7.0))?;
            rt.BeginDraw();
            rt.FillGeometry(&shape, &target.brush, None);
            let drawn = rt.EndDraw(None, None);
            let _ = DestroyWindow(hwnd);
            drawn
        }
    }
}

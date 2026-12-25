//! Retained controls and layout in DIPs. Drawing and hit testing share these rectangles.
use std::{ops::Deref, rc::Rc, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use crate::{
    indexer::IconPixels,
    plugins::{icon::DISPLAY_SIZE, store::IconSource},
};

pub const STORE_SEARCH: &str = "store-search";
const PLUGIN_ICON_SIZE: f32 = DISPLAY_SIZE as f32;
const PLUGIN_ICON_GAP: f32 = 12.;

#[derive(Clone)]
pub(super) enum PluginImage {
    Installed(Arc<IconPixels>),
    Store(IconSource),
}

#[derive(Clone)]
pub(super) struct PluginTile {
    pub letter: String,
    pub color: u32,
    pub image: Option<PluginImage>,
}

impl PluginTile {
    fn new(id: &str, name: &str, image: Option<PluginImage>) -> Self {
        const PALETTE: [u32; 8] = [
            0x315D91, 0x356557, 0x67468A, 0x8B4559, 0x855238, 0x316379, 0x494F94, 0x63602E,
        ];
        let hash = id.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
        let letter = name
            .trim_start()
            .graphemes(true)
            .next()
            .or_else(|| id.graphemes(true).next())
            .unwrap_or_default()
            .to_uppercase();
        Self {
            letter,
            color: PALETTE[hash as usize % PALETTE.len()],
            image,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EntryStyle {
    Installed,
    Card,
    Detail,
}

#[derive(Clone)]
pub struct PluginEntry {
    pub style: EntryStyle,
    pub status: String,
    pub author: Option<String>,
    pub state: &'static str,
    pub picture: Option<IconSource>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PluginLink {
    Tab,
    Quiet,
    Danger,
}

#[derive(Clone)]
pub enum Kind {
    Toggle(bool),
    Select {
        choices: Vec<(String, String)>,
        selected: usize,
    },
    Slider {
        value: i64,
        min: i64,
        max: i64,
    },
    Text(String),
    Button(String),
    Link(String),
    Heading,
    PluginEntry(PluginEntry),
    PluginPicture(Option<IconSource>),
    PluginLink(PluginLink),
    PluginPrompt,
    PluginButton {
        label: &'static str,
        width: f32,
        offset: f32,
        destructive: bool,
    },
    /// A hex colour with a swatch of its last saved value.
    Color(String),
}
#[derive(Clone)]
pub struct Control {
    data: Rc<ControlData>,
    pub enabled: bool,
    pub rect: D2D_RECT_F,
    pub badge_rect: Option<D2D_RECT_F>,
}
#[derive(Clone)]
pub struct ControlData {
    pub id: String,
    pub label: String,
    pub hint: String,
    pub kind: Kind,
    pub trailing: f32,
    pub tooltip: Option<&'static str>,
    pub official: bool,
    pub unit: String,
    pub selected: bool,
    pub(super) plugin_tile: Option<PluginTile>,
}
impl Deref for Control {
    type Target = ControlData;

    fn deref(&self) -> &Self::Target {
        &self.data
    }
}
impl Control {
    pub fn new(id: &str, label: &str, hint: &str, kind: Kind, enabled: bool) -> Self {
        Self {
            data: Rc::new(ControlData {
                id: id.into(),
                label: label.into(),
                hint: hint.into(),
                kind,
                trailing: 0.,
                tooltip: None,
                official: false,
                unit: String::new(),
                selected: false,
                plugin_tile: None,
            }),
            enabled,
            rect: D2D_RECT_F::default(),
            badge_rect: None,
        }
    }
    pub fn matches(&self, query: &str) -> bool {
        let caption = match &self.kind {
            Kind::Button(s) | Kind::Link(s) if self.label.is_empty() => s,
            _ => &self.label,
        };
        matched(caption, query).is_some()
            || matched(&self.hint, query).is_some()
            || self
                .id
                .strip_prefix("plugin:")
                .is_some_and(|id| matched(id, query).is_some())
    }

    pub fn with_unit(mut self, unit: &str) -> Self {
        Rc::make_mut(&mut self.data).unit = unit.into();
        self
    }

    pub fn with_selected(mut self, selected: bool) -> Self {
        Rc::make_mut(&mut self.data).selected = selected;
        self
    }

    pub fn reserve_trailing(mut self, width: f32) -> Self {
        Rc::make_mut(&mut self.data).trailing = width;
        self
    }

    pub fn with_tooltip(mut self, text: &'static str) -> Self {
        Rc::make_mut(&mut self.data).tooltip = Some(text);
        self
    }

    pub fn with_official(mut self, official: bool) -> Self {
        Rc::make_mut(&mut self.data).official = official;
        self
    }

    pub(super) fn with_plugin_tile(mut self, id: &str, image: Option<PluginImage>) -> Self {
        let tile = PluginTile::new(id, &self.label, image);
        Rc::make_mut(&mut self.data).plugin_tile = Some(tile);
        self
    }

    pub(super) fn icon_size(&self) -> f32 {
        match &self.kind {
            Kind::PluginEntry(entry) => match entry.style {
                EntryStyle::Installed => 36.,
                EntryStyle::Card => 30.,
                EntryStyle::Detail => 56.,
            },
            _ => PLUGIN_ICON_SIZE,
        }
    }

    pub(super) fn label_left(&self, r: D2D_RECT_F) -> f32 {
        let padding = if matches!(&self.kind, Kind::PluginEntry(entry) if entry.style == EntryStyle::Card) {
            12.
        } else {
            0.
        };
        r.left
            + padding
            + if self.plugin_tile.is_some() {
                self.icon_size() + PLUGIN_ICON_GAP
            } else {
                0.
            }
    }

    pub(super) fn picture_source(&self) -> Option<&IconSource> {
        match &self.kind {
            Kind::PluginEntry(entry) => entry.picture.as_ref(),
            Kind::PluginPicture(source) => source.as_ref(),
            _ => None,
        }
    }

    pub fn tooltip(&self) -> Option<(&'static str, D2D_RECT_F)> {
        if self.official {
            self.badge_rect.map(|rect| ("Official plugin", rect))
        } else {
            self.tooltip.map(|text| (text, self.rect))
        }
    }

    pub fn set_slider_value(&mut self, value: i64) {
        if let Kind::Slider { value: shown, .. } = &mut Rc::make_mut(&mut self.data).kind {
            *shown = value;
        }
    }

    pub fn focusable(&self) -> bool {
        self.enabled && !matches!(self.kind, Kind::Heading | Kind::PluginPrompt | Kind::PluginPicture(_))
    }
}
pub const SIDEBAR: f32 = 184.;
pub const INSET: f32 = 48.;
pub const GROUP: f32 = 108.;
pub const HEADER: f32 = 124.;

pub fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

pub fn contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn label_top(c: &Control, r: D2D_RECT_F) -> f32 {
    match &c.kind {
        Kind::PluginEntry(entry) => {
            r.top
                + match entry.style {
                    EntryStyle::Installed => 13.,
                    EntryStyle::Card => super::plugins_page::picture_height(r) + 12.,
                    EntryStyle::Detail => 6.,
                }
        }
        _ => (r.top + r.bottom) / 2. - if c.hint.is_empty() { 10. } else { 22. },
    }
}

pub fn layout(controls: &mut [Control], width: f32, welcome: bool) -> f32 {
    let main = if welcome { INSET } else { SIDEBAR + INSET };
    let left = if welcome { main } else { main + GROUP };
    layout_at(controls, main, left, width - INSET, HEADER + 12., welcome) + 20.
}

pub(super) fn layout_at(controls: &mut [Control], main: f32, left: f32, right: f32, mut y: f32, welcome: bool) -> f32 {
    let start = y;
    let mut previous = rect(left, y, right, y);
    let mut channel = 0;
    let mut channels_top = 0.;
    for c in controls {
        if welcome && matches!(c.id.as_str(), "next" | "back") {
            continue;
        }
        if section(c) {
            if y > start {
                y += 32.;
            }
            c.rect = rect(main, y + 4., left - 8., y + 34.);
            continue;
        }
        if let Kind::PluginButton { width, offset, .. } = c.kind {
            let right = previous.right - offset;
            c.rect = right_field(&rect(previous.left, previous.top, right, previous.bottom), width, 28.);
            continue;
        }
        if inline(&c.id) {
            c.rect = if matches!(c.id.as_str(), "record" | "record_dock")
                || c.id.starts_with("plugin-shortcut-record:")
                || c.id.starts_with("plugin-path:")
                || c.id.starts_with("plugin-secret-clear:")
            {
                right_field(&previous, 120., 28.)
            } else {
                rect(
                    previous.right - 50.,
                    previous.bottom - 34.,
                    previous.right,
                    previous.bottom - 6.,
                )
            };
            continue;
        }
        if is_channel(&c.id) {
            if channel == 0 {
                channels_top = y;
                y += 60.;
            }
            let span = (right - left) / 4.;
            let x = left + channel as f32 * span;
            c.rect = rect(x, channels_top, x + span - 8., channels_top + 60.);
            channel += 1;
            continue;
        }
        channel = 0;
        let height = match &c.kind {
            Kind::PluginEntry(entry) => super::plugins_page::entry_height(entry, right - left),
            Kind::PluginPrompt if c.label.chars().count() > 64 || right - left < 360. => 84.,
            Kind::PluginPrompt => 62.,
            Kind::Heading if c.label.len() > 100 => 74.,
            Kind::Text(_) if matches!(c.id.as_str(), "search_url" | "folder") => 84.,
            Kind::Text(_) if c.id == STORE_SEARCH => 44.,
            _ if c.hint.contains('\n') => 90.,
            _ if !c.hint.is_empty() => 72.,
            _ => 54.,
        };
        c.rect = rect(left, y, right, y + height);
        previous = c.rect;
        y += height;
    }
    y
}

pub fn right_field(r: &D2D_RECT_F, width: f32, height: f32) -> D2D_RECT_F {
    let mid = (r.top + r.bottom) / 2.;
    rect(r.right - width, mid - height / 2., r.right, mid + height / 2.)
}

pub fn select_field(r: &D2D_RECT_F) -> D2D_RECT_F {
    right_field(r, ((r.right - r.left) * 0.49).clamp(92., 220.), 28.)
}

fn segments_width(choices: &[(String, String)]) -> f32 {
    choices.iter().map(|(_, label)| segment_width(label)).sum::<f32>() + 4.
}

pub fn choice_field(c: &Control, r: &D2D_RECT_F, choices: &[(String, String)]) -> D2D_RECT_F {
    if swatches(&c.id) {
        right_field(r, choices.len() as f32 * 24., 28.)
    } else if segmented(&c.id) {
        right_field(r, segments_width(choices), 28.)
    } else {
        select_field(r)
    }
}

pub fn segment_width(label: &str) -> f32 {
    (label.len() as f32 * 7. + 16.).max(38.)
}

pub fn choice_at(c: &Control, x: f32) -> Option<usize> {
    let Kind::Select { choices, .. } = &c.kind else {
        return None;
    };
    let field = choice_field(c, &c.rect, choices);
    let mut left = field.left + if segmented(&c.id) { 2. } else { 0. };
    if !segmented(&c.id) && !swatches(&c.id) {
        return None;
    }
    for (index, (_, label)) in choices.iter().enumerate() {
        let width = if swatches(&c.id) { 24. } else { segment_width(label) };
        if (left..left + width).contains(&x) {
            return Some(index);
        }
        left += width;
    }
    None
}

pub fn slider_track(r: &D2D_RECT_F) -> D2D_RECT_F {
    let field = right_field(r, ((r.right - r.left) * 0.48).clamp(100., 202.), 22.);
    rect(field.left + 8., field.top, field.right - 52., field.bottom)
}

pub fn text_field(c: &Control, r: &D2D_RECT_F) -> D2D_RECT_F {
    let field = match c.id.as_str() {
        "find" => *r,
        STORE_SEARCH => rect(r.left, r.top + 4., r.right, r.top + 36.),
        "hotkey" | "dock_hotkey" => {
            let field = right_field(r, ((r.right - r.left) * 0.62).clamp(185., 280.), 28.);
            rect(field.left, field.top, field.right - 126., field.bottom)
        }
        "search_url" | "folder" => rect(
            r.left,
            r.bottom - 34.,
            r.right - if c.id == "folder" { 56. } else { 0. },
            r.bottom - 6.,
        ),
        id if is_channel(id) => rect(r.left, r.top + 24., r.right, r.top + 52.),
        _ => select_field(r),
    };
    // Leave room for a button laid out on the same row.
    if c.trailing > 0. {
        rect(field.left, field.top, field.right - c.trailing, field.bottom)
    } else {
        field
    }
}

pub fn section(c: &Control) -> bool {
    c.id.starts_with("group:")
}

pub fn inline(id: &str) -> bool {
    matches!(id, "record" | "record_dock" | "add-folder")
        || id.starts_with("plugin-shortcut-record:")
        || id.starts_with("plugin-path:")
        || id.starts_with("plugin-secret-clear:")
}

pub fn is_channel(id: &str) -> bool {
    matches!(id, "red" | "green" | "blue" | "alpha")
}

pub fn segmented(id: &str) -> bool {
    matches!(id, "theme" | "backdrop" | "dock_edge" | "layout")
}

pub fn swatches(id: &str) -> bool {
    matches!(id, "highlight_color" | "preset")
}

/// The first case-insensitive match, as byte offsets into the original text.
pub fn matched(text: &str, query: &str) -> Option<std::ops::Range<usize>> {
    if query.is_empty() {
        return None;
    }
    text.char_indices().find_map(|(start, _)| {
        let mut end = start;
        let mut folded = text[start..].chars().flat_map(|c| {
            end += c.len_utf8();
            c.to_lowercase()
        });
        query
            .chars()
            .flat_map(char::to_lowercase)
            .all(|c| folded.next() == Some(c))
            .then_some(end)
            .map(|end| start..end)
    })
}

pub fn next_focus(controls: &[Control], current: Option<usize>, backwards: bool) -> Option<usize> {
    let order: Vec<_> = controls
        .iter()
        .enumerate()
        .filter(|(_, c)| c.focusable())
        .map(|(i, _)| i)
        .collect();
    if order.is_empty() {
        return None;
    }
    let pos = current.and_then(|c| order.iter().position(|i| *i == c));
    let next = match pos {
        None => {
            if backwards {
                order.len() - 1
            } else {
                0
            }
        }
        Some(p) => {
            if backwards {
                (p + order.len() - 1) % order.len()
            } else {
                (p + 1) % order.len()
            }
        }
    };
    order.get(next).copied()
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_tile_uses_the_first_grapheme_and_a_stable_id_color() {
        let accented = PluginTile::new("media@wisp", "  e\u{301}cran", None);
        assert_eq!(accented.letter, "E\u{301}");
        let renamed = PluginTile::new("media@wisp", "👩‍💻 Tools", None);
        assert_eq!(renamed.letter, "👩‍💻");
        let unnamed = PluginTile::new("media@wisp", "  ", None);
        assert_eq!(unnamed.letter, "M");
        assert_eq!(accented.color, 0x67468A);
        assert_eq!(renamed.color, accented.color);
        assert_eq!(unnamed.color, accented.color);
        assert_ne!(
            PluginTile::new("color-picker@wisp", "Media", None).color,
            accented.color
        );
    }

    #[test]
    fn layout_and_focus_skip_labels_and_disabled_controls_and_wrap() {
        let mut c = vec![
            Control::new("group:test", "Group", "", Kind::Heading, true),
            Control::new("a", "A", "", Kind::Toggle(true), true),
            Control::new("b", "B", "", Kind::Button("B".into()), false),
            Control::new("c", "C", "Hint", Kind::Text("".into()), true),
        ];
        let end = layout(&mut c, 720., false);
        assert!(end > c[3].rect.bottom);
        assert!(c[1..].windows(2).all(|w| w[0].rect.bottom == w[1].rect.top));
        assert_eq!(c[3].rect.right, 720. - INSET);
        assert_eq!(next_focus(&c, None, false), Some(1));
        assert_eq!(next_focus(&c, Some(1), false), Some(3));
        assert_eq!(next_focus(&c, Some(3), false), Some(1));
        assert_eq!(next_focus(&c, Some(1), true), Some(3));
    }
}

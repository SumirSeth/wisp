//! Wisp companion protocol for the local named pipe.
//!
//! Wisp starts executable plugins with `--pipe "<name>" --data "<absolute path>"`.
//! Store plugin-owned files in the data folder. It survives disable and update.
//! Uninstall attempts to delete it. User settings are read-only to the plugin.
//! Executable companions run with the user's permissions.

#![no_std]
#![forbid(unsafe_code)]

use core::{fmt, num::NonZeroU64, ops::Deref};

/// Connection state machines for Wisp and its companions.
pub mod lifecycle;
mod wire;

pub use wire::{HEADER, MAX_FRAME, decode, encode, payload_len};

/// The protocol version required in plugin manifests.
pub const API: &str = "0.1";

/// Maximum settings per snapshot.
pub const MAX_SETTINGS: usize = 12;
/// Maximum setting key length in bytes.
pub const MAX_SETTING_KEY: usize = 32;
/// Maximum setting value length in UTF-8 bytes.
pub const MAX_SETTING_TEXT: usize = 256;

/// Maximum package ID length in bytes.
pub const MAX_ID: usize = 48;
/// Maximum buttons per dock section.
pub const MAX_BUTTONS: usize = 6;
/// Maximum dock sections per plugin.
pub const MAX_SECTIONS: usize = 8;
/// Maximum section ID length in bytes.
pub const MAX_SECTION_ID: usize = 24;
/// Maximum icon registrations per connection.
pub const MAX_ICONS: usize = 32;
/// Maximum registered icon side length in pixels.
pub const MAX_ICON_SIDE: usize = 48;
/// Maximum display language tag length in bytes.
pub const MAX_LANGUAGE: usize = 85;
const ICON_BYTES: usize = MAX_ICON_SIDE * MAX_ICON_SIDE * 4;
/// Maximum menu entries per section.
pub const MAX_MENU: usize = 16;
/// Maximum tooltip length in UTF-8 bytes.
pub const MAX_TOOLTIP: usize = 384;
/// Maximum general-purpose label length in UTF-8 bytes.
pub const MAX_LABEL: usize = 80;
/// Maximum rows per hover card.
pub const MAX_HOVER_ROWS: usize = 8;
/// A progress row's whole is split into this many steps.
pub const PROGRESS_STEPS: u16 = 1000;
/// The most samples a graph carries. Each sample is a percentage.
pub const MAX_GRAPH_SAMPLES: usize = 48;
/// Maximum application ID length in UTF-8 bytes.
pub const MAX_APP_ID: usize = 256;
/// Maximum card or notification title length in UTF-8 bytes.
pub const MAX_TITLE: usize = 128;

// Launcher routes.
/// Longest launcher query sent to a plugin, in UTF-8 bytes.
pub const MAX_QUERY: usize = 256;
/// Launcher query text, which can be empty when the keyword has no argument.
pub type QueryText = Text<MAX_QUERY, true>;
/// Most launcher results a plugin sends in one message.
pub const MAX_LAUNCHER_ITEMS: usize = 8;
/// Maximum launcher result title length in UTF-8 bytes.
pub const MAX_LAUNCHER_TITLE: usize = 80;
/// Maximum launcher result subtitle length in UTF-8 bytes.
pub const MAX_LAUNCHER_SUBTITLE: usize = 120;
/// Extra actions a launcher row lists when the user presses Tab.
pub const MAX_ITEM_ACTIONS: usize = 3;
/// Maximum launcher action label length in UTF-8 bytes.
pub const MAX_ACTION_LABEL: usize = 32;
/// The longest side of a card's image, in pixels.
pub const MAX_ART_SIDE: usize = 64;
const ART_BYTES: usize = MAX_ART_SIDE * MAX_ART_SIDE * 3;

// --- Now tiles and notifications ---
/// The most Now tiles one plugin can declare.
pub const MAX_TILES: usize = 4;
/// Maximum tile ID length in bytes.
pub const MAX_TILE_ID: usize = 24;
/// The longest text a tile shows as its value.
pub const MAX_TILE_TEXT: usize = 32;
/// The longest notification body.
pub const MAX_NOTICE: usize = 160;

/// A framing, validation or lifecycle error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The frame length or output buffer size is invalid.
    Length,
    /// The message has an unsupported version.
    Version,
    /// A field has an invalid tag.
    Tag,
    /// A well-framed API 0.1 message with an unrecognized route and opaque payload.
    UnknownRoute(u8),
    /// Text violates its format or size limit.
    Text,
    /// A collection has an invalid size.
    Count,
    /// A numeric value falls outside its range.
    Number,
    /// A known message has extra payload bytes.
    Trailing,
    /// The operation is invalid in the current state.
    State,
    /// The message belongs to another connection generation.
    Stale,
    /// The operation reached or passed its deadline.
    Deadline,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "invalid protocol length",
            Self::Version => "unsupported protocol version",
            Self::Tag => "invalid protocol field tag",
            Self::UnknownRoute(_) => "unknown protocol route",
            Self::Text => "invalid protocol text",
            Self::Count => "invalid protocol item count",
            Self::Number => "invalid protocol number",
            Self::Trailing => "extra bytes after protocol message",
            Self::State => "unexpected protocol message",
            Self::Stale => "stale protocol message",
            Self::Deadline => "protocol deadline expired",
        })
    }
}

impl core::error::Error for Error {}

/// Inline UTF-8 text with a configurable byte limit and empty-string policy.
#[derive(Clone, PartialEq, Eq)]
pub struct Text<const N: usize, const ALLOW_EMPTY: bool = false> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize, const ALLOW_EMPTY: bool> Text<N, ALLOW_EMPTY> {
    /// Copies text that meets this field's byte limit and character rules.
    pub fn new(text: &str) -> Result<Self, Error> {
        if (!ALLOW_EMPTY && text.is_empty()) || text.len() > N || text.chars().any(char::is_control) {
            return Err(Error::Text);
        }
        let mut bytes = [0; N];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Ok(Self { bytes, len: text.len() })
    }

    /// Converts valid text to a value.
    pub fn optional(text: &str) -> Option<Self> {
        Self::new(text).ok()
    }

    /// Borrows the validated text.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).expect("Text is constructed from UTF-8")
    }
}

impl<const N: usize, const ALLOW_EMPTY: bool> fmt::Debug for Text<N, ALLOW_EMPTY> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(f)
    }
}

/// An inline list with capacity N.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List<T, const N: usize> {
    items: [T; N],
    len: usize,
}

impl<T: Default, const N: usize> Default for List<T, N> {
    fn default() -> Self {
        Self {
            items: core::array::from_fn(|_| T::default()),
            len: 0,
        }
    }
}

impl<T, const N: usize> List<T, N> {
    /// Appends an item if the list has capacity.
    pub fn push(&mut self, item: T) -> Result<(), Error> {
        *self.items.get_mut(self.len).ok_or(Error::Count)? = item;
        self.len += 1;
        Ok(())
    }
}

impl<T, const N: usize> Deref for List<T, N> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.items[..self.len]
    }
}

/// A read-only snapshot of the host's effective settings, including defaults.
/// The companion receives snapshots without replying. Settings edits go through Wisp.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings(List<Option<(Text<MAX_SETTING_KEY>, SettingValue)>, MAX_SETTINGS>);

/// A typed setting value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Settings use bounded inline storage without an allocator.
pub enum SettingValue {
    /// A boolean setting.
    Toggle(bool),
    /// A signed integer setting.
    Number(i64),
    /// A plain text setting.
    Text(Text<MAX_SETTING_TEXT>),
    /// A colour setting carried as text.
    Color(Text<MAX_SETTING_TEXT>),
    /// A filesystem path carried as text.
    Path(Text<MAX_SETTING_TEXT>),
    /// A secret setting carried as text.
    Secret(Text<MAX_SETTING_TEXT>),
}

/// Checks the byte limit and allowed characters for a setting key.
pub fn valid_setting_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_SETTING_KEY
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Checks the byte limit and single-line requirements for a setting value.
pub fn valid_setting_text(text: &str) -> bool {
    text.len() <= MAX_SETTING_TEXT
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

impl SettingValue {
    /// Creates a text setting, allowing an empty value.
    pub fn text(text: &str) -> Result<Self, Error> {
        if !valid_setting_text(text) {
            return Err(Error::Text);
        }
        let mut bytes = [0; MAX_SETTING_TEXT];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Ok(Self::Text(Text { bytes, len: text.len() }))
    }

    /// Creates a colour setting from validated setting text.
    pub fn color(text: &str) -> Result<Self, Error> {
        Self::variant(text, Self::Color)
    }

    /// Creates a path setting from validated setting text.
    pub fn path(text: &str) -> Result<Self, Error> {
        Self::variant(text, Self::Path)
    }

    /// Creates a secret setting from validated setting text.
    pub fn secret(text: &str) -> Result<Self, Error> {
        Self::variant(text, Self::Secret)
    }

    fn variant(text: &str, wrap: fn(Text<MAX_SETTING_TEXT>) -> Self) -> Result<Self, Error> {
        match Self::text(text)? {
            Self::Text(value) => Ok(wrap(value)),
            _ => Err(Error::Tag),
        }
    }

    /// The text of every value that carries one.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(value) | Self::Color(value) | Self::Path(value) | Self::Secret(value) => Some(value.as_str()),
            Self::Toggle(_) | Self::Number(_) => None,
        }
    }
}

impl Settings {
    /// Appends a validated setting with a unique key.
    pub fn push(&mut self, key: &str, value: SettingValue) -> Result<(), Error> {
        if !valid_setting_key(key)
            || self.iter().any(|(existing, _)| existing == key)
            || value.as_text().is_some_and(|text| !valid_setting_text(text))
        {
            return Err(Error::Text);
        }
        self.0.push(Some((Text::new(key)?, value)))
    }

    /// Visits settings in insertion order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &SettingValue)> {
        self.0.iter().map(|slot| {
            let (key, value) = slot.as_ref().expect("initialized settings entry");
            (key.as_str(), value)
        })
    }
}

/// A package name and publisher separated by @. Keeping this value inline lets
/// layout and drag targets carry an ID without allocating or interning strings.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PluginId {
    bytes: [u8; MAX_ID],
    len: u8,
}

impl PluginId {
    /// Parses a package ID in package@publisher form.
    pub fn parse(text: &str) -> Option<Self> {
        let word = |part: &str| {
            let bytes = part.as_bytes();
            bytes.first().is_some_and(u8::is_ascii_lowercase)
                && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
                && bytes
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        };
        let (name, publisher) = text.split_once('@')?;
        if text.len() > MAX_ID || !word(name) || !word(publisher) {
            return None;
        }
        let mut bytes = [0; MAX_ID];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Some(Self {
            bytes,
            len: text.len() as u8,
        })
    }

    /// Borrows the validated package ID.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).expect("plugin IDs are ASCII")
    }
}

impl fmt::Debug for PluginId {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(output)
    }
}

/// A zero-based index in the manifest's section list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Section(u8);

impl Section {
    /// The first manifest slot, at index zero.
    pub const FIRST: Self = Self(0);

    /// Creates a section index within the protocol limit.
    pub const fn new(index: u8) -> Option<Self> {
        if (index as usize) < MAX_SECTIONS {
            Some(Self(index))
        } else {
            None
        }
    }

    /// Returns the zero-based manifest index.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Checks the syntax and byte limit of a manifest section ID.
pub fn valid_section_id(id: &str) -> bool {
    valid_slug(id, MAX_SECTION_ID)
}

fn valid_slug(id: &str, max: usize) -> bool {
    id.len() <= max
        && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The screen edge occupied by the dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// The bottom screen edge.
    Bottom,
    /// The left screen edge.
    Left,
    /// The right screen edge.
    Right,
}

/// The host's appearance and display preferences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Environment {
    /// Whether the dock uses its dark appearance.
    pub dark: bool,
    /// The host accent colour in RGB order.
    pub accent: [u8; 3],
    /// The dock's screen edge.
    pub edge: Edge,
    /// Effective display DPI. A value of 96 means 100% scale.
    pub dpi: core::num::NonZeroU16,
    /// The host's display language tag.
    pub language: Text<MAX_LANGUAGE>,
    /// Whether the host prefers reduced motion.
    pub reduced_motion: bool,
}

/// The pixel format of a registered icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconFormat {
    /// One alpha byte per pixel, tinted by the host.
    Mask,
    /// Premultiplied red, green, blue and alpha bytes per pixel.
    Rgba,
}

impl IconFormat {
    const fn channels(self) -> usize {
        match self {
            Self::Mask => 1,
            Self::Rgba => 4,
        }
    }

    fn valid_pixels(self, pixels: &[u8]) -> bool {
        self == Self::Mask
            || pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|[r, g, b, a]| r <= a && g <= a && b <= a)
    }
}

/// A square alpha mask or premultiplied RGBA image, top row first.
#[derive(Clone, PartialEq, Eq)]
pub struct IconImage {
    side: u8,
    format: IconFormat,
    pixels: [u8; ICON_BYTES],
}

impl IconImage {
    /// Copies a square icon after validating its dimensions and pixel data.
    pub fn new(side: usize, format: IconFormat, pixels: &[u8]) -> Result<Self, Error> {
        if !(1..=MAX_ICON_SIDE).contains(&side) {
            return Err(Error::Count);
        }
        if pixels.len() != side * side * format.channels() {
            return Err(Error::Length);
        }
        if !format.valid_pixels(pixels) {
            return Err(Error::Number);
        }
        let mut image = Self {
            side: side as u8,
            format,
            pixels: [0; ICON_BYTES],
        };
        image.pixels[..pixels.len()].copy_from_slice(pixels);
        Ok(image)
    }

    /// Returns the side length in pixels.
    pub const fn side(&self) -> usize {
        self.side as usize
    }

    /// Returns the icon's pixel format.
    pub const fn format(&self) -> IconFormat {
        self.format
    }

    /// Borrows the pixel bytes in row order.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels[..self.side() * self.side() * self.format.channels()]
    }
}

impl fmt::Debug for IconImage {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(output, "IconImage({0}x{0}, {1:?})", self.side, self.format)
    }
}

/// A nonzero protocol identifier or revision.
pub type Number = NonZeroU64;
/// The buttons of one dock section.
pub type Buttons = List<Button, MAX_BUTTONS>;
/// The menu entries of one dock section.
pub type Menu = List<MenuItem, MAX_MENU>;

/// What Wisp does when the user activates a control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    /// Opens the Now panel.
    #[default]
    OpenNow,
    /// Sends the action to the companion.
    Plugin(u16),
    /// Opens the launcher in this plugin's keyword mode, ready for typing.
    /// Without a keyword it opens the launcher as is.
    OpenLauncher,
    /// Opens an app declared by the plugin's manifest `[[open]]` list, by its
    /// zero-based index. Wisp ignores an index the manifest does not declare.
    OpenApp(u8),
}

/// A built-in glyph, app icon or plugin-registered icon.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // App IDs use fixed inline storage.
pub enum Icon {
    /// The music glyph.
    #[default]
    Music,
    /// The play glyph.
    Play,
    /// The pause glyph.
    Pause,
    /// The system icon for an application ID.
    App(Text<MAX_APP_ID>),
    /// The previous glyph.
    Previous,
    /// The next glyph.
    Next,
    /// The timer glyph.
    Timer,
    /// The game glyph.
    Game,
    /// The note glyph.
    Note,
    /// Registered icon, using the host's icon colour for a mask.
    Custom(u16),
    /// Registered icon, using the host's accent colour for a mask.
    CustomAccent(u16),
    /// Short text that fits in a button.
    Label(Text<8>),
}

/// A square, opaque image: rows of RGB bytes, top row first.
#[derive(Clone, PartialEq, Eq)]
pub struct Art {
    side: u8,
    pixels: [u8; ART_BYTES],
}

impl Art {
    /// Copies square RGB artwork after validating the dimensions and byte count.
    pub fn new(side: usize, rgb: &[u8]) -> Result<Self, Error> {
        if !(1..=MAX_ART_SIDE).contains(&side) {
            return Err(Error::Count);
        }
        if rgb.len() != side * side * 3 {
            return Err(Error::Length);
        }
        let mut pixels = [0; ART_BYTES];
        pixels[..rgb.len()].copy_from_slice(rgb);
        Ok(Self {
            side: side as u8,
            pixels,
        })
    }

    /// Returns the side length in pixels.
    pub fn side(&self) -> usize {
        usize::from(self.side)
    }

    /// Borrows the artwork bytes in RGB order.
    pub fn rgb(&self) -> &[u8] {
        &self.pixels[..self.side() * self.side() * 3]
    }
}

impl fmt::Debug for Art {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Art({0}x{0})", self.side)
    }
}

/// How a section lays out its card in the dock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CardLayout {
    /// The full card: title, optional subtitle and art, with the section's buttons.
    #[default]
    Full,
    /// An app-icon-sized slot showing only the art, or the app or fallback icon.
    /// A click runs the card's action and a sideways drag runs its swipe action.
    Compact,
}

/// The actions a card offers to a sideways drag: the card follows the pointer
/// and reveals the glyph for the side it uncovers. Each is a plugin action ID,
/// sent back as an activation on release past the threshold. Only actions the
/// session allows are set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swipe {
    /// Runs when the card is dragged toward the start of the dock.
    pub previous: Option<u16>,
    /// Runs when the card is dragged toward the end of the dock.
    pub next: Option<u16>,
    /// What the revealed glyph shows.
    pub kind: SwipeKind,
}

/// The glyph a swipe reveals behind its card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwipeKind {
    /// Previous and Next track glyphs, as Media uses to skip songs.
    #[default]
    Tracks,
    /// A chevron toward the content the swipe brings in, for stepping
    /// through a card's items.
    Items,
}

/// What a section is showing, such as the playing track: a title, an optional
/// second line and an image. Without an image, the app's icon stands in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    /// The primary display text.
    pub title: Text<MAX_TITLE>,
    /// The optional secondary display text.
    pub subtitle: Option<Text<MAX_TITLE>>,
    /// The application ID used for fallback artwork.
    pub app: Option<Text<MAX_APP_ID>>,
    /// The card's RGB artwork.
    pub art: Option<Art>,
    /// The icon shown for the row or control.
    pub icon: Option<Icon>,
    /// The action associated with the control or request.
    pub action: Option<Action>,
    /// The companion action for wheel input, if any.
    pub scroll: Option<u16>,
    /// A sideways drag on the card, when the section offers one.
    pub swipe: Option<Swipe>,
    /// A subtle history drawn behind the title and subtitle.
    pub graph: Option<Graph>,
    /// The card's presentation style.
    pub layout: CardLayout,
    /// Draws the app-style running indicator below a Compact card.
    pub indicator: bool,
}

/// A dock button with optional interactions and decoration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Button {
    /// The icon shown for the row or control.
    pub icon: Icon,
    /// The action associated with the control or request.
    pub action: Option<Action>,
    /// The companion action for wheel input, if any.
    pub scroll: Option<u16>,
    /// An optional visual indicator.
    pub badge: Option<Badge>,
    /// A sparkline drawn in place of the icon. At most one button in a view
    /// may carry one, so the frame stays small.
    pub graph: Option<Graph>,
}

/// A row in a dock section menu.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Menu rows use bounded inline storage.
pub enum MenuItem {
    /// A visual separator between menu entries.
    Separator,
    /// A menu entry with a label and an action.
    Item {
        /// The display label.
        label: Text<MAX_LABEL>,
        /// The icon shown for the row or control.
        icon: Option<Icon>,
        /// The action sent when the user picks the entry.
        action: Action,
        /// Whether this row displays a check mark.
        checked: bool,
        /// Whether this row is unavailable for activation.
        disabled: bool,
    },
}

impl MenuItem {
    /// Creates an enabled, unchecked menu item.
    pub fn new(label: Text<MAX_LABEL>, action: Action) -> Self {
        Self::Item {
            label,
            icon: None,
            action,
            checked: false,
            disabled: false,
        }
    }

    /// Returns the row's configured action, if any.
    pub fn action(&self) -> Option<Action> {
        match self {
            Self::Item {
                action,
                disabled: false,
                ..
            } => Some(*action),
            _ => None,
        }
    }
}

impl Default for MenuItem {
    fn default() -> Self {
        Self::new(Text::new("Open Now").expect("valid label"), Action::OpenNow)
    }
}

// --- Hover cards and badges -------------------------------------------------

/// A short history for a sparkline, oldest sample first. Each sample is a
/// percentage from 0 to 100, so the host can scale it without more context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    samples: List<u8, MAX_GRAPH_SAMPLES>,
}

impl Default for Graph {
    /// Zeroed storage, not one default per slot: no loop for the proofs to
    /// unwind.
    fn default() -> Self {
        Self {
            samples: List {
                items: [0; MAX_GRAPH_SAMPLES],
                len: 0,
            },
        }
    }
}

impl Graph {
    /// Copies a bounded series of samples from 0 through 100.
    pub fn new(samples: &[u8]) -> Result<Self, Error> {
        let mut graph = Self::default();
        for &sample in samples {
            graph.push(sample)?;
        }
        Ok(graph)
    }

    /// Adds one percentage sample at the newest end.
    pub fn push(&mut self, sample: u8) -> Result<(), Error> {
        if sample > 100 {
            return Err(Error::Number);
        }
        self.samples.push(sample)
    }

    /// The samples, oldest first.
    pub fn samples(&self) -> &[u8] {
        &self.samples
    }
}

/// A row of a section's hover card. Wisp draws the card; the plugin only
/// describes its content.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Rows use bounded inline storage.
pub enum HoverRow {
    /// A label on the left and a value on the right.
    Text {
        /// The display label.
        label: Text<MAX_LABEL>,
        /// The value shown next to the label.
        value: Text<MAX_LABEL>,
    },
    /// An icon, custom or built in, then a line of text.
    IconText {
        /// The row icon.
        icon: Icon,
        /// The displayed text.
        text: Text<MAX_LABEL>,
    },
    /// A label over a bar filled to `fraction` of [`PROGRESS_STEPS`].
    Progress {
        /// The label above the progress bar.
        label: Text<MAX_LABEL>,
        /// The filled portion, in progress steps.
        fraction: u16,
    },
    /// A label on the left, a value on the right and a sparkline under them.
    Graph {
        /// The display label.
        label: Text<MAX_LABEL>,
        /// The value shown next to the label.
        value: Text<MAX_LABEL>,
        /// The row's sparkline samples.
        graph: Graph,
    },
    /// A quieter, single line of secondary text, such as an artist or album.
    Line {
        /// The displayed text.
        text: Text<MAX_LABEL>,
    },
    /// Playback progress through a track or other timed item. `duration_ms`
    /// must be positive and `position_ms` may not pass it.
    Timeline {
        /// The elapsed playback time in milliseconds.
        position_ms: u32,
        /// The total playback duration in milliseconds.
        duration_ms: u32,
        /// Whether playback is running.
        playing: bool,
    },
}

/// What a section shows when the pointer rests on it: a title and a few rows.
/// It replaces the section's tooltip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverCard {
    /// The primary display text.
    pub title: Text<MAX_LABEL>,
    rows: List<Option<HoverRow>, MAX_HOVER_ROWS>,
}

impl HoverCard {
    /// Creates a hover card with a title and no rows.
    pub fn new(title: Text<MAX_LABEL>) -> Self {
        Self {
            title,
            rows: List::default(),
        }
    }

    /// Appends a validated row if space remains.
    pub fn push(&mut self, row: HoverRow) -> Result<(), Error> {
        if matches!(row, HoverRow::Progress { fraction, .. } if fraction > PROGRESS_STEPS)
            || matches!(
                row,
                HoverRow::Timeline {
                    position_ms,
                    duration_ms,
                    ..
                } if duration_ms == 0 || position_ms > duration_ms
            )
        {
            return Err(Error::Number);
        }
        self.rows.push(Some(row))
    }

    /// Visits the hover rows in display order.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &HoverRow> {
        self.rows.iter().map(|row| row.as_ref().expect("initialized hover row"))
    }
}

/// A small mark at a part's top right: a dot, or a count capped at "99+".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Badge {
    /// A small indicator dot.
    #[default]
    Dot,
    /// A numeric indicator.
    Count(u16),
}

// ---------------------------------------------------------------------------

/// The contents and interactions of one dock section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockView {
    /// The fallback tooltip text.
    pub tooltip: Text<MAX_TOOLTIP>,
    /// Drawn before the buttons.
    pub card: Option<Card>,
    buttons: Buttons,
    /// The section's context menu.
    pub menu: Menu,
    /// The optional hover card displayed in place of the tooltip.
    pub hover: Option<HoverCard>,
    /// An optional visual indicator.
    pub badge: Option<Badge>,
}

/// At most one button may draw a graph, which bounds a view's frame.
fn valid_button_graphs(buttons: &[Button]) -> Result<(), Error> {
    if buttons.iter().filter(|button| button.graph.is_some()).count() > 1 {
        return Err(Error::Count);
    }
    Ok(())
}

impl DockView {
    /// Creates a button view and validates its button graph limit.
    pub fn new(tooltip: Text<MAX_TOOLTIP>, buttons: Buttons, menu: Menu) -> Result<Self, Error> {
        if buttons.is_empty() {
            return Err(Error::Count);
        }
        valid_button_graphs(&buttons)?;
        Ok(Self {
            tooltip,
            card: None,
            buttons,
            menu,
            hover: None,
            badge: None,
        })
    }

    /// A section with a card as its only dock part. The card can also carry input actions.
    pub fn card_only(tooltip: Text<MAX_TOOLTIP>, card: Card, menu: Menu) -> Self {
        Self {
            tooltip,
            card: Some(card),
            buttons: Buttons::default(),
            menu,
            hover: None,
            badge: None,
        }
    }

    /// Borrows the buttons in display order.
    pub fn buttons(&self) -> &[Button] {
        &self.buttons
    }

    /// The card, if any, then each button.
    pub fn parts(&self) -> usize {
        usize::from(self.card.is_some()) + self.buttons.len()
    }

    /// The action of the part at `index`, counted as in [`DockView::parts`].
    pub fn action_at(&self, index: usize) -> Option<Action> {
        match (&self.card, index) {
            (Some(card), 0) => card.action,
            (Some(_), index) => self.buttons.get(index - 1)?.action,
            (None, index) => self.buttons.get(index)?.action,
        }
    }

    /// The wheel action of the part at the same index used by clicks.
    pub fn scroll_at(&self, index: usize) -> Option<u16> {
        match (&self.card, index) {
            (Some(card), 0) => card.scroll,
            (Some(_), index) => self.buttons.get(index - 1)?.scroll,
            (None, index) => self.buttons.get(index)?.scroll,
        }
    }

    /// Whether the view offers `action` anywhere: its card, including the
    /// card's swipe, its buttons or its menu.
    pub fn has_action(&self, action: Action) -> bool {
        self.card.as_ref().is_some_and(|card| {
            card.action == Some(action)
                || card.swipe.is_some_and(|swipe| {
                    [swipe.previous, swipe.next]
                        .into_iter()
                        .flatten()
                        .any(|id| Action::Plugin(id) == action)
                })
        }) || self.buttons.iter().any(|button| button.action == Some(action))
            || self.menu.iter().any(|item| item.action() == Some(action))
    }
}

// --- Now tiles and notifications ---

/// A zero-based index in the manifest's tile list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileIndex(u8);

impl TileIndex {
    /// The first manifest slot, at index zero.
    pub const FIRST: Self = Self(0);

    /// Creates a tile index within the protocol limit.
    pub const fn new(index: u8) -> Option<Self> {
        if (index as usize) < MAX_TILES {
            Some(Self(index))
        } else {
            None
        }
    }

    /// Returns the zero-based manifest index.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Checks the syntax and byte limit of a manifest tile ID.
pub fn valid_tile_id(id: &str) -> bool {
    valid_slug(id, MAX_TILE_ID)
}

/// What a Now tile shows besides its label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TileState {
    /// The tile shows an off state.
    #[default]
    Off,
    /// The tile shows an on state.
    On,
    /// Short text, such as "12:30" or "42%".
    Value(Text<MAX_TILE_TEXT>),
}

/// One Now tile as its plugin describes it. Wisp draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tile {
    /// The icon shown for the row or control.
    pub icon: Option<Icon>,
    /// The display label.
    pub label: Text<MAX_LABEL>,
    /// The tile's displayed state.
    pub state: TileState,
    /// The plugin action a click sends, if the tile can be used.
    pub action: Option<u16>,
    /// Whether the user can activate the tile.
    pub enabled: bool,
}

impl Tile {
    /// Creates a tile with the given label and default state.
    pub fn new(label: Text<MAX_LABEL>) -> Self {
        Self {
            icon: None,
            label,
            state: TileState::Off,
            action: None,
            enabled: true,
        }
    }
}

// --- end Now tiles and notifications ---

/// Maximum main clock text length in UTF-8 bytes.
pub const MAX_CLOCK_TEXT: usize = 8;
/// Maximum clock caption length in UTF-8 bytes.
pub const MAX_CLOCK_CAPTION: usize = 16;

/// The clock's two lines. Omitted text uses the clock's normal time and date.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockFace {
    /// Optional main clock text.
    pub text: Option<Text<MAX_CLOCK_TEXT>>,
    /// Optional secondary clock text.
    pub caption: Option<Text<MAX_CLOCK_CAPTION>>,
    /// Replaces the date or caption with a line filled to this many of PROGRESS_STEPS.
    pub progress: Option<u16>,
    /// Whether the clock requests a visual highlight.
    pub attention: bool,
}

/// The displayed clock face receives clicks and wheel scrolls only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClockInput {
    /// A click on the clock.
    Click,
    /// Signed, nonzero wheel notches over the clock.
    Scroll(core::num::NonZeroI16),
}

/// A version-specific, closed set of messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// A protocol 0.1 message.
    V01(Route),
}

/// The messages carried by protocol 0.1.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Inline view storage keeps the wire path allocation free.
pub enum Route {
    /// The host's latest appearance and display preferences.
    Environment(Environment),
    /// An icon registration for the rest of the connection.
    RegisterIcon {
        /// The identifier used by custom icon references.
        id: u16,
        /// The registered pixel data.
        image: IconImage,
    },
    /// The host's complete effective settings snapshot.
    Settings(Settings),
    /// Starts the handshake for the named plugin.
    Initialize {
        /// The ID that identifies this message's request.
        id: Number,
        /// The plugin's package ID.
        plugin: PluginId,
    },
    /// Acknowledges the handshake request.
    Initialized {
        /// The ID that identifies this message's request.
        id: Number,
    },
    /// Publishes a new dock section revision.
    DockView {
        /// The dock section's manifest index.
        section: Section,
        /// The revision number for the section, tile or clock.
        revision: Number,
        /// The section contents, or None to hide the section.
        view: Option<DockView>,
    },
    /// Asks the companion to handle a dock section action.
    Activate {
        /// The dock section's manifest index.
        section: Section,
        /// The ID that identifies this message's request.
        id: Number,
        /// The revision number for the section, tile or clock.
        revision: Number,
        /// The action associated with the control or request.
        action: u16,
    },
    /// Answers a dock action, scroll or launcher result request.
    Activated {
        /// The dock section's manifest index.
        section: Section,
        /// The ID that identifies this message's request.
        id: Number,
        /// Whether the companion accepted the action.
        accepted: bool,
    },
    /// Wheel input over a part. Replied to with Activated. Keep action IDs
    /// stable across view revisions so queued wheel input keeps its meaning.
    Scroll {
        /// The dock section's manifest index.
        section: Section,
        /// The ID that identifies this message's request.
        id: Number,
        /// The revision number for the section, tile or clock.
        revision: Number,
        /// The action associated with the control or request.
        action: u16,
        /// Signed wheel movement in notches.
        notches: core::num::NonZeroI16,
    },
    /// Reveal the dock and highlight this section, or clear the highlight.
    Attention {
        /// The dock section's manifest index.
        section: Section,
        /// Whether the section is requesting attention.
        active: bool,
    },
    /// A plugin shortcut was pressed, by its manifest index. Replied to with
    /// ShortcutDone.
    Shortcut {
        /// The ID that identifies this message's request.
        id: Number,
        /// The shortcut's manifest index.
        shortcut: u8,
    },
    /// The companion finished handling Shortcut.
    ShortcutDone {
        /// The ID that identifies this message's request.
        id: Number,
    },
    // --- Now tiles and notifications ---
    /// One Now tile's content, or None to hide it.
    TileView {
        /// The tile's manifest index.
        tile: TileIndex,
        /// The revision number for the section, tile or clock.
        revision: Number,
        /// The tile contents, or None to hide the tile.
        view: Option<Tile>,
    },
    /// A click on a Now tile. Replied to with TileActivated.
    TileActivate {
        /// The tile's manifest index.
        tile: TileIndex,
        /// The ID that identifies this message's request.
        id: Number,
        /// The revision number for the section, tile or clock.
        revision: Number,
        /// The action associated with the control or request.
        action: u16,
    },
    /// Answers an action request for a Now tile.
    TileActivated {
        /// The tile's manifest index.
        tile: TileIndex,
        /// The ID that identifies this message's request.
        id: Number,
        /// Whether the companion accepted the action.
        accepted: bool,
    },
    /// A notification shown under the plugin's name. Its optional action is independent of tiles.
    Notify {
        /// The primary display text.
        title: Text<MAX_TITLE>,
        /// The notification body.
        body: Text<MAX_NOTICE>,
        /// The action associated with the control or request.
        action: Option<u16>,
    },

    // Launcher routes. Kept together and appended so the existing tags stay put.
    /// Ask a plugin for launcher results. `id` rises with each keystroke.
    /// A bare keyword sends empty text while normal search continues. A keyword
    /// followed by a space opens keyword mode and sends only the text after that
    /// first space, including empty text. Keyword mode shows only results from
    /// that plugin and caps the argument at `MAX_QUERY` UTF-8 bytes.
    Query {
        /// The increasing launcher query ID.
        id: Number,
        /// The typed search text or keyword argument.
        text: QueryText,
    },
    /// Launcher results for query `id`, sent in pieces until `done`.
    Results {
        /// The query that produced these results.
        id: Number,
        /// Whether this is the final batch for the query.
        done: bool,
        /// The results in this batch.
        items: LauncherItems,
    },
    /// Open a launcher result of query `id`. Replied to with Activated.
    OpenResult {
        /// The query that produced the selected result.
        id: Number,
        /// The action associated with the control or request.
        action: u16,
    },
    /// Publishes a clock face. The lowest-ID enabled plugin with a face receives clock input.
    /// Send None to withdraw this face and let another plugin or the built-in clock show.
    ClockView {
        /// The revision number for the section, tile or clock.
        revision: Number,
        /// The clock face, or None to withdraw it.
        face: Option<ClockFace>,
    },
    /// A click or wheel input on the built-in clock. Replied to with ClockActivated.
    ClockActivate {
        /// The ID that identifies this message's request.
        id: Number,
        /// The clock input and any signed wheel movement.
        input: ClockInput,
    },
    /// Answers a clock input request.
    ClockActivated {
        /// The ID that identifies this message's request.
        id: Number,
        /// Whether the companion accepted the action.
        accepted: bool,
    },
    /// A click on an actionable notification. Replied to with NotificationActivated.
    NotificationActivate {
        /// The ID that identifies this message's request.
        id: Number,
        /// The action associated with the control or request.
        action: u16,
    },
    /// Answers a notification action request.
    NotificationActivated {
        /// The ID that identifies this message's request.
        id: Number,
        /// Whether the companion accepted the action.
        accepted: bool,
    },
}

// Launcher types.
/// The bounded batch of items in one results message.
pub type LauncherItems = List<LauncherItem, MAX_LAUNCHER_ITEMS>;

/// One row a plugin offers to the launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherItem {
    /// The primary display text.
    pub title: Text<MAX_LAUNCHER_TITLE>,
    /// The optional secondary display text.
    pub subtitle: Option<Text<MAX_LAUNCHER_SUBTITLE>>,
    /// The icon shown for the row or control.
    pub icon: Option<Icon>,
    /// Sent back with OpenResult on Enter or click; the launcher then closes.
    pub action: u16,
    /// Listed when the user presses Tab on the row.
    pub more: List<ItemAction, MAX_ITEM_ACTIONS>,
    /// The text an action with [`Then::Fill`] puts after the keyword.
    pub fill: Option<QueryText>,
}

impl LauncherItem {
    /// Creates a launcher result with a title and a primary action.
    pub fn new(title: Text<MAX_LAUNCHER_TITLE>, action: u16) -> Self {
        Self {
            title,
            subtitle: None,
            icon: None,
            action,
            more: List::default(),
            fill: None,
        }
    }

    /// Whether the row is well formed: an action that fills the launcher
    /// needs text to fill it with.
    pub fn valid(&self) -> bool {
        self.fill.is_some() || !self.more.iter().any(|more| more.then == Then::Fill)
    }
}

/// One of a launcher row's extra actions, sent back with OpenResult.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemAction {
    /// The display label.
    pub label: Text<MAX_ACTION_LABEL>,
    /// The companion ID for this secondary action.
    pub action: u16,
    /// What the launcher does after selecting this action.
    pub then: Then,
    /// The icon shown for the row or control.
    pub icon: ActionIcon,
}

impl Default for ItemAction {
    fn default() -> Self {
        // Only fills unused list slots; the placeholder is never encoded.
        Self {
            label: Text::new("?").expect("valid placeholder"),
            action: 0,
            then: Then::Close,
            icon: ActionIcon::Row,
        }
    }
}

/// The icon on an extra action's row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActionIcon {
    /// The icon of the row the action belongs to.
    #[default]
    Row,
    /// The copy glyph.
    Copy,
    /// The edit glyph.
    Edit,
    /// The delete glyph.
    Delete,
    /// Registered icon, using the host's icon colour for a mask.
    Custom(u16),
}

/// What the launcher does after sending an extra action to the plugin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Then {
    /// Closes, as Enter does.
    #[default]
    Close,
    /// Stays open in keyword mode and asks the plugin again, so its rows
    /// show the change.
    Stay,
    /// Stays open and replaces the text after the keyword with the row's
    /// `fill`, ready to edit.
    Fill,
}

impl Default for LauncherItem {
    fn default() -> Self {
        // Only fills unused list slots; the placeholder is never encoded.
        Self::new(Text::new("?").expect("valid placeholder"), 0)
    }
}

#[cfg(kani)]
mod proofs;

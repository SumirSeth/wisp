#![no_std]
#![forbid(unsafe_code)]

use core::{fmt, num::NonZeroU64, ops::Deref};

pub mod lifecycle;
mod wire;

pub use wire::{HEADER, MAX_FRAME, decode, encode, payload_len};

pub const API: &str = "0.1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Version {
    #[default]
    V01,
    V02,
}

impl Version {
    pub fn parse(api: &str) -> Option<Self> {
        match api {
            API => Some(Self::V01),
            "0.2" => Some(Self::V02),
            _ => None,
        }
    }

    pub fn message(self, route: Route) -> Message {
        match self {
            Self::V01 => Message::V01(route),
            Self::V02 => Message::V02(Route02::Common(route)),
        }
    }
}
pub const MAX_SETTINGS: usize = 12;
pub const MAX_SETTING_KEY: usize = 32;
pub const MAX_SETTING_TEXT: usize = 256;

pub const MAX_ID: usize = 48;
pub const MAX_BUTTONS: usize = 3;
pub const MAX_MENU: usize = 6;
pub const MAX_TOOLTIP: usize = 384;
pub const MAX_LABEL: usize = 80;
pub const MAX_APP_ID: usize = 256;
pub const MAX_TITLE: usize = 128;
/// The longest side of a card's image, in pixels.
pub const MAX_ART_SIDE: usize = 64;
const ART_BYTES: usize = MAX_ART_SIDE * MAX_ART_SIDE * 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Length,
    Version,
    Tag,
    Text,
    Count,
    Number,
    Trailing,
    State,
    Stale,
    Deadline,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "invalid protocol length",
            Self::Version => "unsupported protocol version",
            Self::Tag => "unknown protocol tag",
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

#[derive(Clone, PartialEq, Eq)]
pub struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    pub fn new(text: &str) -> Result<Self, Error> {
        if text.is_empty() || text.len() > N || text.chars().any(char::is_control) {
            return Err(Error::Text);
        }
        let mut bytes = [0; N];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Ok(Self { bytes, len: text.len() })
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).expect("Text is constructed from UTF-8")
    }
}

impl<const N: usize> fmt::Debug for Text<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(f)
    }
}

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

/// A full snapshot of a companion's declared settings, including defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings(List<Option<(Text<MAX_SETTING_KEY>, SettingValue)>, MAX_SETTINGS>);

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Settings use bounded inline storage without an allocator.
pub enum SettingValue {
    Toggle(bool),
    Number(i64),
    Text(Text<MAX_SETTING_TEXT>),
}

pub fn valid_setting_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_SETTING_KEY
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub fn valid_setting_text(text: &str) -> bool {
    text.len() <= MAX_SETTING_TEXT
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

impl SettingValue {
    pub fn text(text: &str) -> Result<Self, Error> {
        if !valid_setting_text(text) {
            return Err(Error::Text);
        }
        let mut bytes = [0; MAX_SETTING_TEXT];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Ok(Self::Text(Text { bytes, len: text.len() }))
    }
}

impl Settings {
    pub fn push(&mut self, key: &str, value: SettingValue) -> Result<(), Error> {
        if !valid_setting_key(key)
            || self.iter().any(|(existing, _)| existing == key)
            || matches!(&value, SettingValue::Text(text) if !valid_setting_text(text.as_str()))
        {
            return Err(Error::Text);
        }
        self.0.push(Some((Text::new(key)?, value)))
    }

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

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).expect("plugin IDs are ASCII")
    }
}

impl fmt::Debug for PluginId {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(output)
    }
}

pub type Number = NonZeroU64;
pub type Buttons = List<Button, MAX_BUTTONS>;
pub type Menu = List<MenuItem, MAX_MENU>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    OpenNow,
    Plugin(u16),
    /// API 0.2. Handle wheel input over this part. Keep action IDs stable
    /// across view revisions so queued wheel input keeps its meaning.
    Scroll(u16),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // App IDs use fixed inline storage.
pub enum Icon {
    #[default]
    Music,
    Play,
    Pause,
    App(Text<MAX_APP_ID>),
    Previous,
    Next,
    /// API 0.2.
    Timer,
    /// API 0.2. Short text that fits in a button.
    Label(Text<8>),
}

/// A square, opaque image: rows of RGB bytes, top row first.
#[derive(Clone, PartialEq, Eq)]
pub struct Art {
    side: u8,
    pixels: [u8; ART_BYTES],
}

impl Art {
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

    pub fn side(&self) -> usize {
        usize::from(self.side)
    }

    pub fn rgb(&self) -> &[u8] {
        &self.pixels[..self.side() * self.side() * 3]
    }
}

impl fmt::Debug for Art {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Art({0}x{0})", self.side)
    }
}

/// What a section is showing, such as the playing track: a title, an optional
/// second line and an image. Without an image, the app's icon stands in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub title: Text<MAX_TITLE>,
    pub subtitle: Option<Text<MAX_TITLE>>,
    pub app: Option<Text<MAX_APP_ID>>,
    pub art: Option<Art>,
    pub action: Option<Action>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Button {
    pub icon: Icon,
    pub action: Option<Action>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub label: Text<MAX_LABEL>,
    pub action: Action,
}

/// The menu item that opens Now. Built without validation, since the text is fixed.
fn open_now() -> Text<MAX_LABEL> {
    const OPEN_NOW: &[u8] = b"Open Now";
    const _: () = assert!(OPEN_NOW.len() <= MAX_LABEL);
    let mut bytes = [0; MAX_LABEL];
    bytes[..OPEN_NOW.len()].copy_from_slice(OPEN_NOW);
    Text {
        bytes,
        len: OPEN_NOW.len(),
    }
}

impl Default for MenuItem {
    fn default() -> Self {
        Self {
            label: open_now(),
            action: Action::OpenNow,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockView {
    pub tooltip: Text<MAX_TOOLTIP>,
    /// Drawn before the buttons.
    pub card: Option<Card>,
    buttons: Buttons,
    timer_card_icon: bool,
    pub menu: Menu,
}

impl DockView {
    pub fn new(tooltip: Text<MAX_TOOLTIP>, buttons: Buttons, menu: Menu) -> Result<Self, Error> {
        if buttons.is_empty() {
            return Err(Error::Count);
        }
        Ok(Self {
            tooltip,
            card: None,
            buttons,
            timer_card_icon: false,
            menu,
        })
    }

    /// Use the timer glyph as the card's fallback image in API 0.2.
    pub fn set_timer_card_icon(&mut self, enabled: bool) {
        self.timer_card_icon = enabled;
    }

    pub fn timer_card_icon(&self) -> bool {
        self.timer_card_icon
    }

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

    pub fn has_action(&self, action: Action) -> bool {
        self.card.as_ref().is_some_and(|card| card.action == Some(action))
            || self.buttons.iter().any(|button| button.action == Some(action))
            || self.menu.iter().any(|item| item.action == action)
    }
}

/// A version-specific, closed set of messages. New wire versions get separate
/// variants and decode tables so their payloads cannot cross version boundaries.
// Use explicit discriminants for the nested versioned enums. Kani can then
// track their active variants without reasoning about payload niches.
#[repr(u8)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    V01(Route),
    V02(Route02),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Shared payloads still use bounded inline storage.
#[repr(u8)]
pub enum Route02 {
    Common(Route),
    /// Scroll over a part with a plugin action. Replied to with Activated.
    Scroll {
        id: Number,
        revision: Number,
        action: u16,
        notches: core::num::NonZeroI16,
    },
    /// Reveal the dock and highlight this section, or clear the highlight.
    Attention {
        active: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Inline view storage keeps the wire path allocation free.
pub enum Route {
    Settings(Settings),
    Initialize { id: Number, plugin: PluginId },
    Initialized { id: Number },
    DockView { revision: Number, view: Option<DockView> },
    Activate { id: Number, revision: Number, action: u16 },
    Activated { id: Number, accepted: bool },
}

#[cfg(kani)]
mod proofs;

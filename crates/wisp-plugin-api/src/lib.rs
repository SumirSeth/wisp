#![no_std]
#![forbid(unsafe_code)]

use core::{fmt, num::NonZeroU64, ops::Deref};

pub mod lifecycle;
mod wire;

pub use wire::{HEADER, MAX_FRAME, decode, encode, payload_len};

pub const API: &str = "0.1";
pub const MAX_ID: usize = 48;
pub const MAX_BUTTONS: usize = 2;
pub const MAX_MENU: usize = 6;
pub const MAX_TOOLTIP: usize = 384;
pub const MAX_LABEL: usize = 80;
pub const MAX_APP_ID: usize = 256;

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
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // App IDs use fixed inline storage.
pub enum Icon {
    #[default]
    Music,
    Play,
    Pause,
    App(Text<MAX_APP_ID>),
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
    buttons: Buttons,
    pub menu: Menu,
}

impl DockView {
    pub fn new(tooltip: Text<MAX_TOOLTIP>, buttons: Buttons, menu: Menu) -> Result<Self, Error> {
        if buttons.is_empty() {
            return Err(Error::Count);
        }
        Ok(Self { tooltip, buttons, menu })
    }

    pub fn buttons(&self) -> &[Button] {
        &self.buttons
    }

    pub fn has_action(&self, action: Action) -> bool {
        self.buttons.iter().any(|button| button.action == Some(action))
            || self.menu.iter().any(|item| item.action == action)
    }
}

/// A version-specific, closed set of messages. New wire versions get separate
/// variants and decode tables so their payloads cannot cross version boundaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    V01(Route),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Inline view storage keeps the wire path allocation free.
pub enum Route {
    Initialize { id: Number, plugin: PluginId },
    Initialized { id: Number },
    DockView { revision: Number, view: Option<DockView> },
    Activate { id: Number, revision: Number, action: u16 },
    Activated { id: Number, accepted: bool },
}

#[cfg(kani)]
mod proofs;

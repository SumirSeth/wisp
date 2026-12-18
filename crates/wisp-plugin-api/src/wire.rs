use super::*;

pub const HEADER: usize = 4;
/// The dock view is larger than a settings snapshot, whose maximum is
/// 2 + 1 + MAX_SETTINGS * (2 + MAX_SETTING_KEY + 1 + 2 + MAX_SETTING_TEXT).
/// Largest 0.2 payload: the version and route, revision, option tag, and a
/// view with its largest tooltip and card, three app buttons and six menu items.
pub const MAX_FRAME: usize = 2
    + 8
    + 1
    + 2
    + MAX_TOOLTIP
    + CARD
    + 1 // API 0.2 card glyph
    + 1
    + MAX_BUTTONS * (1 + 2 + MAX_APP_ID + 3)
    + 1
    + MAX_MENU * (2 + MAX_LABEL + 3);

const _: () = assert!(2 + 1 + MAX_SETTINGS * (2 + MAX_SETTING_KEY + 1 + 2 + MAX_SETTING_TEXT) <= MAX_FRAME);

/// A card's tag, title, subtitle, app, image and action.
const CARD: usize = 1 + (2 + MAX_TITLE) + (1 + 2 + MAX_TITLE) + (1 + 2 + MAX_APP_ID) + (1 + 1 + ART_BYTES) + 3;

pub fn payload_len(header: [u8; HEADER]) -> Result<usize, Error> {
    let value = u32::from_le_bytes(header);
    if !(2..=MAX_FRAME as u32).contains(&value) {
        return Err(Error::Length);
    }
    Ok(value as usize)
}

pub fn decode(frame: &[u8]) -> Result<Message, Error> {
    let (header, payload) = frame.split_first_chunk::<HEADER>().ok_or(Error::Length)?;
    if payload.len() != payload_len(*header)? {
        return Err(Error::Length);
    }
    let mut input = Input(payload);
    let message = match input.byte()? {
        1 => {
            let tag = input.byte()?;
            Message::V01(input.route(Version::V01, tag)?)
        }
        2 => Message::V02(input.route02()?),
        _ => return Err(Error::Version),
    };
    if !input.0.is_empty() {
        return Err(Error::Trailing);
    }
    Ok(message)
}

pub fn encode(message: &Message, frame: &mut [u8]) -> Result<usize, Error> {
    let (header, payload) = frame.split_first_chunk_mut::<HEADER>().ok_or(Error::Length)?;
    let mut output = Output {
        bytes: payload,
        written: 0,
    };
    match message {
        Message::V01(route) => {
            output.byte(1)?;
            output.route(Version::V01, route)?;
        }
        Message::V02(route) => {
            output.byte(2)?;
            match route {
                Route02::Common(route) => output.route(Version::V02, route)?,
                Route02::Scroll {
                    id,
                    revision,
                    action,
                    notches,
                } => {
                    output.byte(7)?;
                    output.number(*id)?;
                    output.number(*revision)?;
                    output.put(&action.to_le_bytes())?;
                    output.put(&notches.get().to_le_bytes())?;
                }
                Route02::Attention { active } => {
                    output.byte(8)?;
                    output.byte(u8::from(*active))?;
                }
            }
        }
    }
    header.copy_from_slice(&(output.written as u32).to_le_bytes());
    Ok(HEADER + output.written)
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn route02(&mut self) -> Result<Route02, Error> {
        match self.byte()? {
            7 => Ok(Route02::Scroll {
                id: self.number()?,
                revision: self.number()?,
                action: self.short()?,
                notches: core::num::NonZeroI16::new(i16::from_le_bytes(self.fixed()?)).ok_or(Error::Number)?,
            }),
            8 => Ok(Route02::Attention {
                active: self.boolean()?,
            }),
            tag @ 1..=6 => Ok(Route02::Common(self.route(Version::V02, tag)?)),
            _ => Err(Error::Tag),
        }
    }

    fn route(&mut self, version: Version, tag: u8) -> Result<Route, Error> {
        Ok(match tag {
            1 => Route::Initialize {
                id: self.number()?,
                plugin: PluginId::parse(self.string::<MAX_ID>()?).ok_or(Error::Text)?,
            },
            2 => Route::Initialized { id: self.number()? },
            3 => Route::DockView {
                revision: self.number()?,
                view: if self.boolean()? {
                    Some(self.view(version)?)
                } else {
                    None
                },
            },
            4 => Route::Activate {
                id: self.number()?,
                revision: self.number()?,
                action: self.short()?,
            },
            5 => Route::Activated {
                id: self.number()?,
                accepted: self.boolean()?,
            },
            6 => {
                let count = usize::from(self.byte()?);
                if count > MAX_SETTINGS {
                    return Err(Error::Count);
                }
                let mut settings = Settings::default();
                for _ in 0..count {
                    let key = self.string::<MAX_SETTING_KEY>()?;
                    let value = match self.byte()? {
                        0 => SettingValue::Toggle(self.boolean()?),
                        1 => SettingValue::Number(i64::from_le_bytes(self.fixed()?)),
                        2 => {
                            let len = usize::from(self.short()?);
                            if len > MAX_SETTING_TEXT {
                                return Err(Error::Text);
                            }
                            let text = core::str::from_utf8(self.take(len)?).map_err(|_| Error::Text)?;
                            SettingValue::text(text)?
                        }
                        _ => return Err(Error::Tag),
                    };
                    settings.push(key, value)?;
                }
                Route::Settings(settings)
            }
            _ => return Err(Error::Tag),
        })
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let (head, tail) = self.0.split_at_checked(count).ok_or(Error::Length)?;
        self.0 = tail;
        Ok(head)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let (head, tail) = self.0.split_first_chunk().ok_or(Error::Length)?;
        self.0 = tail;
        Ok(*head)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        let [value] = self.fixed()?;
        Ok(value)
    }

    fn boolean(&mut self) -> Result<bool, Error> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Tag),
        }
    }

    fn short(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.fixed()?))
    }

    fn number(&mut self) -> Result<Number, Error> {
        Number::new(u64::from_le_bytes(self.fixed()?)).ok_or(Error::Number)
    }

    fn string<const N: usize>(&mut self) -> Result<&'a str, Error> {
        let len = usize::from(self.short()?);
        if len == 0 || len > N {
            return Err(Error::Text);
        }
        core::str::from_utf8(self.take(len)?).map_err(|_| Error::Text)
    }

    fn text<const N: usize>(&mut self) -> Result<Text<N>, Error> {
        Text::new(self.string::<N>()?)
    }

    fn action(&mut self, version: Version) -> Result<Option<Action>, Error> {
        match self.byte()? {
            0 => Ok(None),
            1 => Ok(Some(Action::OpenNow)),
            2 => Ok(Some(Action::Plugin(self.short()?))),
            3 if version == Version::V02 => Ok(Some(Action::Scroll(self.short()?))),
            _ => Err(Error::Tag),
        }
    }

    fn card(&mut self, version: Version) -> Result<Card, Error> {
        let title = self.text()?;
        let subtitle = if self.boolean()? { Some(self.text()?) } else { None };
        let app = if self.boolean()? { Some(self.text()?) } else { None };
        let art = if self.boolean()? {
            let side = usize::from(self.byte()?);
            if !(1..=MAX_ART_SIDE).contains(&side) {
                return Err(Error::Count);
            }
            Some(Art::new(side, self.take(side * side * 3)?)?)
        } else {
            None
        };
        Ok(Card {
            title,
            subtitle,
            app,
            art,
            action: self.action(version)?,
        })
    }

    fn view(&mut self, version: Version) -> Result<DockView, Error> {
        let tooltip = self.text()?;
        let card = if self.boolean()? {
            Some(self.card(version)?)
        } else {
            None
        };
        let timer_card_icon = version == Version::V02 && card.is_some() && self.boolean()?;
        let count = usize::from(self.byte()?);
        if !(1..=MAX_BUTTONS).contains(&count) {
            return Err(Error::Count);
        }
        let mut buttons = Buttons::default();
        for _ in 0..count {
            let icon = match self.byte()? {
                0 => Icon::Music,
                1 => Icon::Play,
                2 => Icon::Pause,
                3 => Icon::App(self.text()?),
                4 => Icon::Previous,
                5 => Icon::Next,
                6 if version == Version::V02 => Icon::Timer,
                7 if version == Version::V02 => Icon::Label(self.text()?),
                _ => return Err(Error::Tag),
            };
            buttons.push(Button {
                icon,
                action: self.action(version)?,
            })?;
        }
        let count = usize::from(self.byte()?);
        if count > MAX_MENU {
            return Err(Error::Count);
        }
        let mut menu = Menu::default();
        for _ in 0..count {
            menu.push(MenuItem {
                label: self.text()?,
                action: self.action(Version::V01)?.ok_or(Error::Tag)?,
            })?;
        }
        let mut view = DockView::new(tooltip, buttons, menu)?;
        view.card = card;
        view.timer_card_icon = timer_card_icon;
        Ok(view)
    }
}

struct Output<'a> {
    bytes: &'a mut [u8],
    written: usize,
}

impl Output<'_> {
    fn route(&mut self, version: Version, route: &Route) -> Result<(), Error> {
        match route {
            Route::Settings(settings) => {
                self.byte(6)?;
                self.byte(settings.iter().len() as u8)?;
                for (key, value) in settings.iter() {
                    self.text(key)?;
                    match value {
                        SettingValue::Toggle(value) => {
                            self.byte(0)?;
                            self.byte(u8::from(*value))?;
                        }
                        SettingValue::Number(value) => {
                            self.byte(1)?;
                            self.put(&value.to_le_bytes())?;
                        }
                        SettingValue::Text(value) => {
                            self.byte(2)?;
                            self.text(value.as_str())?;
                        }
                    }
                }
            }
            Route::Initialize { id, plugin } => {
                self.byte(1)?;
                self.number(*id)?;
                self.text(plugin.as_str())?;
            }
            Route::Initialized { id } => {
                self.byte(2)?;
                self.number(*id)?;
            }
            Route::DockView { revision, view } => {
                self.byte(3)?;
                self.number(*revision)?;
                self.byte(u8::from(view.is_some()))?;
                if let Some(view) = view {
                    self.view(view, version)?;
                }
            }
            Route::Activate { id, revision, action } => {
                self.byte(4)?;
                self.number(*id)?;
                self.number(*revision)?;
                self.put(&action.to_le_bytes())?;
            }
            Route::Activated { id, accepted } => {
                self.byte(5)?;
                self.number(*id)?;
                self.byte(u8::from(*accepted))?;
            }
        }
        Ok(())
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let remaining = self.bytes.get_mut(self.written..).ok_or(Error::Length)?;
        let target = remaining.get_mut(..bytes.len()).ok_or(Error::Length)?;
        target.copy_from_slice(bytes);
        self.written += bytes.len();
        Ok(())
    }

    fn byte(&mut self, value: u8) -> Result<(), Error> {
        self.put(&[value])
    }

    fn number(&mut self, value: Number) -> Result<(), Error> {
        self.put(&value.get().to_le_bytes())
    }

    fn text(&mut self, value: &str) -> Result<(), Error> {
        let bytes = value.as_bytes();
        let len = u16::try_from(bytes.len()).map_err(|_| Error::Length)?;
        self.put(&len.to_le_bytes())?;
        self.put(bytes)
    }

    fn action(&mut self, action: Option<Action>, version: Version) -> Result<(), Error> {
        match action {
            None => self.byte(0),
            Some(Action::OpenNow) => self.byte(1),
            Some(Action::Plugin(id)) => {
                self.byte(2)?;
                self.put(&id.to_le_bytes())
            }
            Some(Action::Scroll(id)) if version == Version::V02 => {
                self.byte(3)?;
                self.put(&id.to_le_bytes())
            }
            Some(Action::Scroll(_)) => Err(Error::Tag),
        }
    }

    fn optional(&mut self, value: Option<&str>) -> Result<(), Error> {
        self.byte(u8::from(value.is_some()))?;
        value.map_or(Ok(()), |value| self.text(value))
    }

    fn card(&mut self, card: &Card, version: Version) -> Result<(), Error> {
        self.text(card.title.as_str())?;
        self.optional(card.subtitle.as_ref().map(Text::as_str))?;
        self.optional(card.app.as_ref().map(Text::as_str))?;
        self.byte(u8::from(card.art.is_some()))?;
        if let Some(art) = &card.art {
            self.byte(art.side() as u8)?;
            self.put(art.rgb())?;
        }
        self.action(card.action, version)
    }

    fn view(&mut self, view: &DockView, version: Version) -> Result<(), Error> {
        if view.timer_card_icon && (version == Version::V01 || view.card.is_none()) {
            return Err(Error::Tag);
        }
        self.text(view.tooltip.as_str())?;
        self.byte(u8::from(view.card.is_some()))?;
        if let Some(card) = &view.card {
            self.card(card, version)?;
            if version == Version::V02 {
                self.byte(u8::from(view.timer_card_icon))?;
            }
        }
        self.byte(view.buttons().len() as u8)?;
        for button in view.buttons() {
            match &button.icon {
                Icon::Music => self.byte(0)?,
                Icon::Play => self.byte(1)?,
                Icon::Pause => self.byte(2)?,
                Icon::App(id) => {
                    self.byte(3)?;
                    self.text(id.as_str())?;
                }
                Icon::Previous => self.byte(4)?,
                Icon::Next => self.byte(5)?,
                Icon::Timer if version == Version::V02 => self.byte(6)?,
                Icon::Label(label) if version == Version::V02 => {
                    self.byte(7)?;
                    self.text(label.as_str())?;
                }
                Icon::Timer | Icon::Label(_) => return Err(Error::Tag),
            }
            self.action(button.action, version)?;
        }
        self.byte(view.menu.len() as u8)?;
        for item in &*view.menu {
            self.text(item.label.as_str())?;
            self.action(Some(item.action), Version::V01)?;
        }
        Ok(())
    }
}

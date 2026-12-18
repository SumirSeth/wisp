use super::*;

pub const HEADER: usize = 4;
/// The dock view is larger than a settings snapshot, whose maximum is
/// 2 + 1 + MAX_SETTINGS * (2 + MAX_SETTING_KEY + 1 + 2 + MAX_SETTING_TEXT).
/// Largest 0.1 payload: the version and route, revision, option tag, and a
/// view with its largest tooltip and card, three app buttons and six menu items.
pub const MAX_FRAME: usize = 2
    + 8
    + 1
    + 2
    + MAX_TOOLTIP
    + CARD
    + 1
    + MAX_BUTTONS * (1 + 2 + MAX_APP_ID + 3 + 3)
    + 1
    + MAX_MENU * (2 + MAX_LABEL + 3);

const _: () = assert!(2 + 1 + MAX_SETTINGS * (2 + MAX_SETTING_KEY + 1 + 2 + MAX_SETTING_TEXT) <= MAX_FRAME);

/// A card's tag, title, subtitle, app, image, glyph, click action and scroll action.
const CARD: usize = 1 + (2 + MAX_TITLE) + (1 + 2 + MAX_TITLE) + (1 + 2 + MAX_APP_ID) + (1 + 1 + ART_BYTES) + 1 + 3 + 3;

pub fn payload_len(header: [u8; HEADER]) -> Result<usize, Error> {
    let value = u32::from_le_bytes(header);
    if !(2..=MAX_FRAME as u32).contains(&value) {
        return Err(Error::Length);
    }
    Ok(value as usize)
}

const VERSION_01: u8 = 1;

pub fn decode(frame: &[u8]) -> Result<Message, Error> {
    let (header, payload) = frame.split_first_chunk::<HEADER>().ok_or(Error::Length)?;
    if payload.len() != payload_len(*header)? {
        return Err(Error::Length);
    }
    let mut input = Input(payload);
    if input.byte()? != VERSION_01 {
        return Err(Error::Version);
    }
    let route = match input.byte()? {
        1 => Route::Initialize {
            id: input.number()?,
            plugin: PluginId::parse(input.string::<MAX_ID>()?).ok_or(Error::Text)?,
        },
        2 => Route::Initialized { id: input.number()? },
        3 => Route::DockView {
            revision: input.number()?,
            view: if input.boolean()? { Some(input.view()?) } else { None },
        },
        4 => Route::Activate {
            id: input.number()?,
            revision: input.number()?,
            action: input.short()?,
        },
        5 => Route::Activated {
            id: input.number()?,
            accepted: input.boolean()?,
        },
        6 => {
            let count = usize::from(input.byte()?);
            if count > MAX_SETTINGS {
                return Err(Error::Count);
            }
            let mut settings = Settings::default();
            for _ in 0..count {
                let key = input.string::<MAX_SETTING_KEY>()?;
                let value = match input.byte()? {
                    0 => SettingValue::Toggle(input.boolean()?),
                    1 => SettingValue::Number(i64::from_le_bytes(input.fixed()?)),
                    2 => {
                        let len = usize::from(input.short()?);
                        if len > MAX_SETTING_TEXT {
                            return Err(Error::Text);
                        }
                        let text = core::str::from_utf8(input.take(len)?).map_err(|_| Error::Text)?;
                        SettingValue::text(text)?
                    }
                    _ => return Err(Error::Tag),
                };
                settings.push(key, value)?;
            }
            Route::Settings(settings)
        }
        7 => Route::Scroll {
            id: input.number()?,
            revision: input.number()?,
            action: input.short()?,
            notches: core::num::NonZeroI16::new(i16::from_le_bytes(input.fixed()?)).ok_or(Error::Number)?,
        },
        8 => Route::Attention {
            active: input.boolean()?,
        },
        _ => return Err(Error::Tag),
    };
    if !input.0.is_empty() {
        return Err(Error::Trailing);
    }
    Ok(Message::V01(route))
}

pub fn encode(message: &Message, frame: &mut [u8]) -> Result<usize, Error> {
    let (header, payload) = frame.split_first_chunk_mut::<HEADER>().ok_or(Error::Length)?;
    let mut output = Output {
        bytes: payload,
        written: 0,
    };
    let Message::V01(route) = message;
    output.byte(VERSION_01)?;
    match route {
        Route::Settings(settings) => {
            output.byte(6)?;
            output.byte(settings.iter().len() as u8)?;
            for (key, value) in settings.iter() {
                output.text(key)?;
                match value {
                    SettingValue::Toggle(value) => {
                        output.byte(0)?;
                        output.byte(u8::from(*value))?;
                    }
                    SettingValue::Number(value) => {
                        output.byte(1)?;
                        output.put(&value.to_le_bytes())?;
                    }
                    SettingValue::Text(value) => {
                        output.byte(2)?;
                        output.text(value.as_str())?;
                    }
                }
            }
        }
        Route::Initialize { id, plugin } => {
            output.byte(1)?;
            output.number(*id)?;
            output.text(plugin.as_str())?;
        }
        Route::Initialized { id } => {
            output.byte(2)?;
            output.number(*id)?;
        }
        Route::DockView { revision, view } => {
            output.byte(3)?;
            output.number(*revision)?;
            output.byte(u8::from(view.is_some()))?;
            if let Some(view) = view {
                output.view(view)?;
            }
        }
        Route::Activate { id, revision, action } => {
            output.byte(4)?;
            output.number(*id)?;
            output.number(*revision)?;
            output.put(&action.to_le_bytes())?;
        }
        Route::Activated { id, accepted } => {
            output.byte(5)?;
            output.number(*id)?;
            output.byte(u8::from(*accepted))?;
        }
        Route::Scroll {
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
        Route::Attention { active } => {
            output.byte(8)?;
            output.byte(u8::from(*active))?;
        }
    }
    header.copy_from_slice(&(output.written as u32).to_le_bytes());
    Ok(HEADER + output.written)
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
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

    fn action(&mut self) -> Result<Option<Action>, Error> {
        match self.byte()? {
            0 => Ok(None),
            1 => Ok(Some(Action::OpenNow)),
            2 => Ok(Some(Action::Plugin(self.short()?))),
            _ => Err(Error::Tag),
        }
    }

    fn scroll(&mut self) -> Result<Option<u16>, Error> {
        if self.boolean()? {
            Ok(Some(self.short()?))
        } else {
            Ok(None)
        }
    }

    fn card(&mut self) -> Result<Card, Error> {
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
            glyph: match self.byte()? {
                0 => None,
                1 => Some(CardGlyph::Timer),
                _ => return Err(Error::Tag),
            },
            action: self.action()?,
            scroll: self.scroll()?,
        })
    }

    fn view(&mut self) -> Result<DockView, Error> {
        let tooltip = self.text()?;
        let card = if self.boolean()? { Some(self.card()?) } else { None };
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
                6 => Icon::Timer,
                7 => Icon::Label(self.text()?),
                _ => return Err(Error::Tag),
            };
            buttons.push(Button {
                icon,
                action: self.action()?,
                scroll: self.scroll()?,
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
                action: self.action()?.ok_or(Error::Tag)?,
            })?;
        }
        let mut view = DockView::new(tooltip, buttons, menu)?;
        view.card = card;
        Ok(view)
    }
}

struct Output<'a> {
    bytes: &'a mut [u8],
    written: usize,
}

impl Output<'_> {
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

    fn action(&mut self, action: Option<Action>) -> Result<(), Error> {
        match action {
            None => self.byte(0),
            Some(Action::OpenNow) => self.byte(1),
            Some(Action::Plugin(id)) => {
                self.byte(2)?;
                self.put(&id.to_le_bytes())
            }
        }
    }

    fn optional(&mut self, value: Option<&str>) -> Result<(), Error> {
        self.byte(u8::from(value.is_some()))?;
        value.map_or(Ok(()), |value| self.text(value))
    }

    fn scroll(&mut self, scroll: Option<u16>) -> Result<(), Error> {
        self.byte(u8::from(scroll.is_some()))?;
        if let Some(action) = scroll {
            self.put(&action.to_le_bytes())?;
        }
        Ok(())
    }

    fn card(&mut self, card: &Card) -> Result<(), Error> {
        self.text(card.title.as_str())?;
        self.optional(card.subtitle.as_ref().map(Text::as_str))?;
        self.optional(card.app.as_ref().map(Text::as_str))?;
        self.byte(u8::from(card.art.is_some()))?;
        if let Some(art) = &card.art {
            self.byte(art.side() as u8)?;
            self.put(art.rgb())?;
        }
        self.byte(match card.glyph {
            None => 0,
            Some(CardGlyph::Timer) => 1,
        })?;
        self.action(card.action)?;
        self.scroll(card.scroll)
    }

    fn view(&mut self, view: &DockView) -> Result<(), Error> {
        self.text(view.tooltip.as_str())?;
        self.byte(u8::from(view.card.is_some()))?;
        if let Some(card) = &view.card {
            self.card(card)?;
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
                Icon::Timer => self.byte(6)?,
                Icon::Label(label) => {
                    self.byte(7)?;
                    self.text(label.as_str())?;
                }
            }
            self.action(button.action)?;
            self.scroll(button.scroll)?;
        }
        self.byte(view.menu.len() as u8)?;
        for item in &*view.menu {
            self.text(item.label.as_str())?;
            self.action(Some(item.action))?;
        }
        Ok(())
    }
}

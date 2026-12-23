use super::*;

/// The byte length of the little-endian payload length prefix.
pub const HEADER: usize = 4;
/// Maximum 0.1 payload, including the version and route bytes.
pub const MAX_FRAME: usize = 2
    + 1
    + 8
    + 1
    + 2
    + MAX_TOOLTIP
    + CARD
    + 1
    // Each button has a graph flag; at most one carries the graph itself.
    + MAX_BUTTONS * (ICON + 3 + 3 + BADGE + 1)
    + GRAPH
    + 1
    + MAX_MENU * (1 + 2 + MAX_LABEL + 1 + ICON + 3 + 2)
    + 1
    + HOVER
    + BADGE;

const ICON: usize = 1 + 2 + MAX_APP_ID;
const BADGE: usize = 1 + 1 + 2;
/// The widest row pairs an app icon with a text label.
const HOVER_ROW: usize = 1 + ICON + (2 + MAX_LABEL);
const HOVER_LINE: usize = 1 + (2 + MAX_LABEL);
const HOVER_TIMELINE: usize = 1 + 4 + 4 + 1;
const GRAPH: usize = 1 + MAX_GRAPH_SAMPLES;
const HOVER_GRAPH: usize = 1 + (2 + MAX_LABEL) + (2 + MAX_LABEL) + GRAPH;
const _: () = assert!(HOVER_LINE <= HOVER_ROW);
const _: () = assert!(HOVER_TIMELINE <= HOVER_ROW);
const _: () = assert!(HOVER_GRAPH <= HOVER_ROW);
const HOVER: usize = (2 + MAX_LABEL) + 1 + MAX_HOVER_ROWS * HOVER_ROW;
const CARD: usize = 1
    + (2 + MAX_TITLE)
    + (1 + 2 + MAX_TITLE)
    + (1 + 2 + MAX_APP_ID)
    + (1 + 1 + ART_BYTES)
    + (1 + ICON)
    + 3
    + 3
    + (1 + 1 + (1 + 2) + (1 + 2))
    + 1
    + GRAPH
    + 1
    + 1;
const _: () = assert!(2 + 1 + MAX_SETTINGS * (2 + MAX_SETTING_KEY + 1 + 2 + MAX_SETTING_TEXT) <= MAX_FRAME);
const _: () = assert!(2 + 2 + 1 + 1 + ICON_BYTES <= MAX_FRAME);
// Now tiles and notifications stay inside the same frame bound.
const TILE: usize = 1 + ICON + (2 + MAX_LABEL) + 1 + (2 + MAX_TILE_TEXT) + 3 + 1;
const TILE_VIEW: usize = 1 + 1 + 8 + 1 + TILE;
const NOTICE: usize = 1 + (2 + MAX_TITLE) + (2 + MAX_NOTICE) + 3;
const _: () = assert!(TILE_VIEW <= MAX_FRAME);
const _: () = assert!(NOTICE <= MAX_FRAME);

// Launcher routes.
const ITEM_ACTION: usize = (2 + MAX_ACTION_LABEL) + 2 + 1 + 3;
const LAUNCHER_ITEM: usize = (2 + MAX_LAUNCHER_TITLE)
    + 1
    + (2 + MAX_LAUNCHER_SUBTITLE)
    + 1
    + ICON
    + 2
    + 1
    + MAX_ITEM_ACTIONS * ITEM_ACTION
    + 1
    + (2 + MAX_QUERY);
const _: () = assert!(2 + 8 + 1 + 1 + MAX_LAUNCHER_ITEMS * LAUNCHER_ITEM <= MAX_FRAME);
const _: () = assert!(2 + 8 + 2 + MAX_QUERY <= MAX_FRAME);

/// Validates the header and returns its declared payload length.
pub fn payload_len(header: [u8; HEADER]) -> Result<usize, Error> {
    let value = u32::from_le_bytes(header);
    if !(2..=MAX_FRAME as u32).contains(&value) {
        return Err(Error::Length);
    }
    Ok(value as usize)
}

const VERSION_01: u8 = 1;

/// Decodes an API 0.1 frame. Unknown routes have opaque bodies and return
/// `Error::UnknownRoute` only after the frame length and version are validated.
pub fn decode(frame: &[u8]) -> Result<Message, Error> {
    let (header, payload) = frame.split_first_chunk::<HEADER>().ok_or(Error::Length)?;
    if payload.len() != payload_len(*header)? {
        return Err(Error::Length);
    }
    let mut input = Input(payload);
    if input.byte()? != VERSION_01 {
        return Err(Error::Version);
    }
    // In debug builds each Route construction reserves a full enum slot.
    // Keep those slots in separate call frames so only the selected route uses one.
    let mut message = Message::V01(Route::Initialized { id: Number::MIN });
    let Message::V01(route) = &mut message;
    match input.byte()? {
        1 => input.decode_initialize(route),
        2 => input.decode_initialized(route),
        3 => input.decode_dock_view(route),
        4 => input.decode_activate(route),
        5 => input.decode_activated(route),
        6 => input.decode_settings(route),
        7 => input.decode_scroll(route),
        8 => input.decode_attention(route),
        9 => input.decode_environment(route),
        10 => input.decode_register_icon(route),
        11 => input.decode_shortcut(route),
        12 => input.decode_shortcut_done(route),
        13 => input.decode_tile_view(route),
        14 => input.decode_tile_activate(route),
        15 => input.decode_tile_activated(route),
        16 => input.decode_notify(route),
        17 => input.decode_query(route),
        18 => input.decode_results(route),
        19 => input.decode_open_result(route),
        20 => input.decode_clock_view(route),
        21 => input.decode_clock_activate(route),
        22 => input.decode_clock_activated(route),
        23 => input.decode_notification_activate(route),
        24 => input.decode_notification_activated(route),
        tag => return Err(Error::UnknownRoute(tag)),
    }?;
    if !input.0.is_empty() {
        return Err(Error::Trailing);
    }
    Ok(message)
}

/// Writes a complete API 0.1 frame and returns its byte length.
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
                output.setting_value(value)?;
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
        Route::DockView {
            section,
            revision,
            view,
        } => {
            output.byte(3)?;
            output.view_header(*section, *revision, view.is_some())?;
            if let Some(view) = view {
                output.view(view)?;
            }
        }
        Route::Activate {
            section,
            id,
            revision,
            action,
        } => {
            output.activation(4, section.0, *id, *revision, *action)?;
        }
        Route::Activated { section, id, accepted } => {
            output.activation_reply(5, section.0, *id, *accepted)?;
        }
        Route::Scroll {
            section,
            id,
            revision,
            action,
            notches,
        } => {
            output.activation(7, section.0, *id, *revision, *action)?;
            output.put(&notches.get().to_le_bytes())?;
        }
        Route::Attention { section, active } => {
            output.byte(8)?;
            output.byte(section.0)?;
            output.byte(u8::from(*active))?;
        }
        Route::Environment(environment) => {
            output.byte(9)?;
            output.environment(environment)?;
        }
        Route::RegisterIcon { id, image } => {
            output.byte(10)?;
            output.registration(IconRegistration {
                id: *id,
                side: image.side(),
                format: image.format(),
                pixels: image.pixels(),
            })?;
        }
        Route::Shortcut { id, shortcut } => {
            output.byte(11)?;
            output.number(*id)?;
            output.byte(*shortcut)?;
        }
        Route::ShortcutDone { id } => {
            output.byte(12)?;
            output.number(*id)?;
        }
        // --- Now tiles and notifications ---
        Route::TileView { tile, revision, view } => {
            output.byte(13)?;
            output.tile_header(*tile, *revision, view.is_some())?;
            if let Some(view) = view {
                output.tile(view)?;
            }
        }
        Route::TileActivate {
            tile,
            id,
            revision,
            action,
        } => {
            output.activation(14, tile.0, *id, *revision, *action)?;
        }
        Route::TileActivated { tile, id, accepted } => {
            output.activation_reply(15, tile.0, *id, *accepted)?;
        }
        Route::Notify { title, body, action } => {
            output.byte(16)?;
            output.text(title.as_str())?;
            output.text(body.as_str())?;
            output.optional_short(*action)?;
        }
        // Launcher routes.
        Route::Query { id, text } => {
            output.byte(17)?;
            output.number(*id)?;
            output.text(text.as_str())?;
        }
        Route::Results { id, done, items } => {
            output.byte(18)?;
            output.number(*id)?;
            output.byte(u8::from(*done))?;
            output.byte(items.len() as u8)?;
            for item in &**items {
                output.launcher_item(item)?;
            }
        }
        Route::NotificationActivate { id, action } => {
            output.byte(23)?;
            output.number(*id)?;
            output.put(&action.to_le_bytes())?;
        }
        Route::NotificationActivated { id, accepted } => {
            output.byte(24)?;
            output.number(*id)?;
            output.byte(u8::from(*accepted))?;
        }
        Route::OpenResult { id, action } => {
            output.byte(19)?;
            output.number(*id)?;
            output.put(&action.to_le_bytes())?;
        }
        Route::ClockView { revision, face } => {
            output.byte(20)?;
            output.number(*revision)?;
            output.byte(u8::from(face.is_some()))?;
            if let Some(face) = face {
                output.clock_face(face)?;
            }
        }
        Route::ClockActivate { id, input } => {
            output.byte(21)?;
            output.number(*id)?;
            output.clock_input(*input)?;
        }
        Route::ClockActivated { id, accepted } => {
            output.byte(22)?;
            output.number(*id)?;
            output.byte(u8::from(*accepted))?;
        }
    }
    header.copy_from_slice(&(output.written as u32).to_le_bytes());
    Ok(HEADER + output.written)
}

struct IconRegistration<'a> {
    id: u16,
    side: usize,
    format: IconFormat,
    pixels: &'a [u8],
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    #[inline(never)]
    fn decode_initialize(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Initialize {
            id: self.number()?,
            plugin: PluginId::parse(self.string::<MAX_ID, false>()?).ok_or(Error::Text)?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_initialized(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Initialized { id: self.number()? };
        Ok(())
    }

    #[inline(never)]
    fn decode_dock_view(&mut self, route: &mut Route) -> Result<(), Error> {
        let (section, revision, present) = self.view_header()?;
        *route = Route::DockView {
            section,
            revision,
            view: None,
        };
        if present {
            let Route::DockView { view, .. } = route else {
                unreachable!();
            };
            self.view(view)?;
        }
        Ok(())
    }

    #[inline(never)]
    fn decode_activate(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Activate {
            section: Section::new(self.byte()?).ok_or(Error::Count)?,
            id: self.number()?,
            revision: self.number()?,
            action: self.short()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_activated(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Activated {
            section: Section::new(self.byte()?).ok_or(Error::Count)?,
            id: self.number()?,
            accepted: self.boolean()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_settings(&mut self, route: &mut Route) -> Result<(), Error> {
        let count = usize::from(self.byte()?);
        if count > MAX_SETTINGS {
            return Err(Error::Count);
        }
        let mut settings = Settings::default();
        for _ in 0..count {
            let key = self.string::<MAX_SETTING_KEY, false>()?;
            let value = self.setting_value()?;
            settings.push(key, value)?;
        }
        *route = Route::Settings(settings);
        Ok(())
    }

    #[inline(never)]
    fn decode_scroll(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Scroll {
            section: Section::new(self.byte()?).ok_or(Error::Count)?,
            id: self.number()?,
            revision: self.number()?,
            action: self.short()?,
            notches: core::num::NonZeroI16::new(i16::from_le_bytes(self.fixed()?)).ok_or(Error::Number)?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_attention(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Attention {
            section: Section::new(self.byte()?).ok_or(Error::Count)?,
            active: self.boolean()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_environment(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Environment(self.environment()?);
        Ok(())
    }

    #[inline(never)]
    fn decode_register_icon(&mut self, route: &mut Route) -> Result<(), Error> {
        let icon = self.registration()?;
        let image = IconImage::new(icon.side, icon.format, icon.pixels)?;
        *route = Route::RegisterIcon { id: icon.id, image };
        Ok(())
    }

    #[inline(never)]
    fn decode_shortcut(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Shortcut {
            id: self.number()?,
            shortcut: self.byte()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_shortcut_done(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::ShortcutDone { id: self.number()? };
        Ok(())
    }

    #[inline(never)]
    fn decode_tile_view(&mut self, route: &mut Route) -> Result<(), Error> {
        let (tile, revision, present) = self.tile_header()?;
        *route = Route::TileView {
            tile,
            revision,
            view: if present { Some(self.tile()?) } else { None },
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_tile_activate(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::TileActivate {
            tile: self.tile_index()?,
            id: self.number()?,
            revision: self.number()?,
            action: self.short()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_tile_activated(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::TileActivated {
            tile: self.tile_index()?,
            id: self.number()?,
            accepted: self.boolean()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_notify(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Notify {
            title: self.text()?,
            body: self.text()?,
            action: self.optional_short()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_notification_activate(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::NotificationActivate {
            id: self.number()?,
            action: self.short()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_notification_activated(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::NotificationActivated {
            id: self.number()?,
            accepted: self.boolean()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_query(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::Query {
            id: self.number()?,
            text: self.query_text()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_results(&mut self, route: &mut Route) -> Result<(), Error> {
        let id = self.number()?;
        let done = self.boolean()?;
        let count = usize::from(self.byte()?);
        if count > MAX_LAUNCHER_ITEMS {
            return Err(Error::Count);
        }
        let mut items = LauncherItems::default();
        for _ in 0..count {
            items.push(self.launcher_item()?)?;
        }
        *route = Route::Results { id, done, items };
        Ok(())
    }

    #[inline(never)]
    fn decode_open_result(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::OpenResult {
            id: self.number()?,
            action: self.short()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_clock_view(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::ClockView {
            revision: self.number()?,
            face: if self.boolean()? {
                Some(self.clock_face()?)
            } else {
                None
            },
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_clock_activate(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::ClockActivate {
            id: self.number()?,
            input: self.clock_input()?,
        };
        Ok(())
    }

    #[inline(never)]
    fn decode_clock_activated(&mut self, route: &mut Route) -> Result<(), Error> {
        *route = Route::ClockActivated {
            id: self.number()?,
            accepted: self.boolean()?,
        };
        Ok(())
    }

    fn clock_face(&mut self) -> Result<ClockFace, Error> {
        let text = if self.boolean()? { Some(self.text()?) } else { None };
        let caption = if self.boolean()? { Some(self.text()?) } else { None };
        let progress = self.optional_short()?;
        if progress.is_some_and(|value| value > PROGRESS_STEPS) {
            return Err(Error::Number);
        }
        Ok(ClockFace {
            text,
            caption,
            progress,
            attention: self.boolean()?,
        })
    }

    fn clock_input(&mut self) -> Result<ClockInput, Error> {
        match self.byte()? {
            0 => Ok(ClockInput::Click),
            1 => Ok(ClockInput::Scroll(
                core::num::NonZeroI16::new(i16::from_le_bytes(self.fixed()?)).ok_or(Error::Number)?,
            )),
            _ => Err(Error::Tag),
        }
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

    fn word(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }

    fn number(&mut self) -> Result<Number, Error> {
        Number::new(u64::from_le_bytes(self.fixed()?)).ok_or(Error::Number)
    }

    fn string<const N: usize, const ALLOW_EMPTY: bool>(&mut self) -> Result<&'a str, Error> {
        let len = usize::from(self.short()?);
        if (!ALLOW_EMPTY && len == 0) || len > N {
            return Err(Error::Text);
        }
        core::str::from_utf8(self.take(len)?).map_err(|_| Error::Text)
    }

    fn text<const N: usize>(&mut self) -> Result<Text<N>, Error> {
        Text::new(self.string::<N, false>()?)
    }

    fn query_text(&mut self) -> Result<QueryText, Error> {
        QueryText::new(self.string::<MAX_QUERY, true>()?)
    }

    fn setting_value(&mut self) -> Result<SettingValue, Error> {
        Ok(match self.byte()? {
            0 => SettingValue::Toggle(self.boolean()?),
            1 => SettingValue::Number(i64::from_le_bytes(self.fixed()?)),
            2 => SettingValue::text(self.setting_text()?)?,
            3 => SettingValue::color(self.setting_text()?)?,
            4 => SettingValue::path(self.setting_text()?)?,
            5 => SettingValue::secret(self.setting_text()?)?,
            _ => return Err(Error::Tag),
        })
    }

    fn setting_text(&mut self) -> Result<&'a str, Error> {
        let len = usize::from(self.short()?);
        if len > MAX_SETTING_TEXT {
            return Err(Error::Text);
        }
        core::str::from_utf8(self.take(len)?).map_err(|_| Error::Text)
    }

    fn action(&mut self) -> Result<Option<Action>, Error> {
        match self.byte()? {
            0 => Ok(None),
            1 => Ok(Some(Action::OpenNow)),
            2 => Ok(Some(Action::Plugin(self.short()?))),
            3 => Ok(Some(Action::OpenLauncher)),
            4 => Ok(Some(Action::OpenApp(self.byte()?))),
            _ => Err(Error::Tag),
        }
    }

    fn badge(&mut self) -> Result<Option<Badge>, Error> {
        if !self.boolean()? {
            return Ok(None);
        }
        Ok(Some(match self.byte()? {
            0 => Badge::Dot,
            1 => Badge::Count(self.short()?),
            _ => return Err(Error::Tag),
        }))
    }

    fn button(&mut self) -> Result<Button, Error> {
        Ok(Button {
            icon: self.icon()?,
            action: self.action()?,
            scroll: self.scroll()?,
            badge: self.badge()?,
            graph: self.optional_graph()?,
        })
    }

    fn hover_row(&mut self) -> Result<HoverRow, Error> {
        Ok(match self.byte()? {
            0 => HoverRow::Text {
                label: self.text()?,
                value: self.text()?,
            },
            1 => HoverRow::IconText {
                icon: self.icon()?,
                text: self.text()?,
            },
            2 => HoverRow::Progress {
                label: self.text()?,
                fraction: self.short()?,
            },
            3 => HoverRow::Line { text: self.text()? },
            4 => HoverRow::Timeline {
                position_ms: self.word()?,
                duration_ms: self.word()?,
                playing: self.boolean()?,
            },
            5 => HoverRow::Graph {
                label: self.text()?,
                value: self.text()?,
                graph: self.graph()?,
            },
            _ => return Err(Error::Tag),
        })
    }

    fn graph(&mut self) -> Result<Graph, Error> {
        let count = usize::from(self.byte()?);
        if count > MAX_GRAPH_SAMPLES {
            return Err(Error::Count);
        }
        let mut graph = Graph::default();
        for _ in 0..count {
            graph.push(self.byte()?)?;
        }
        Ok(graph)
    }

    fn optional_graph(&mut self) -> Result<Option<Graph>, Error> {
        if self.boolean()? {
            Ok(Some(self.graph()?))
        } else {
            Ok(None)
        }
    }

    fn hover_card(&mut self) -> Result<HoverCard, Error> {
        let mut card = HoverCard::new(self.text()?);
        let count = usize::from(self.byte()?);
        if count > MAX_HOVER_ROWS {
            return Err(Error::Count);
        }
        for _ in 0..count {
            card.push(self.hover_row()?)?;
        }
        Ok(card)
    }

    fn scroll(&mut self) -> Result<Option<u16>, Error> {
        if self.boolean()? {
            Ok(Some(self.short()?))
        } else {
            Ok(None)
        }
    }

    fn swipe(&mut self) -> Result<Option<Swipe>, Error> {
        if !self.boolean()? {
            return Ok(None);
        }
        let kind = match self.byte()? {
            0 => SwipeKind::Tracks,
            1 => SwipeKind::Items,
            _ => return Err(Error::Tag),
        };
        Ok(Some(Swipe {
            previous: self.optional_short()?,
            next: self.optional_short()?,
            kind,
        }))
    }

    fn icon(&mut self) -> Result<Icon, Error> {
        Ok(match self.byte()? {
            0 => Icon::Music,
            1 => Icon::Play,
            2 => Icon::Pause,
            3 => Icon::App(self.text()?),
            4 => Icon::Previous,
            5 => Icon::Next,
            6 => Icon::Timer,
            7 => Icon::Label(self.text()?),
            8 => Icon::Custom(self.short()?),
            9 => Icon::CustomAccent(self.short()?),
            10 => Icon::Game,
            11 => Icon::Note,
            _ => return Err(Error::Tag),
        })
    }

    fn optional_icon(&mut self) -> Result<Option<Icon>, Error> {
        if self.boolean()? {
            Ok(Some(self.icon()?))
        } else {
            Ok(None)
        }
    }

    fn launcher_item(&mut self) -> Result<LauncherItem, Error> {
        let mut item = LauncherItem::new(self.text()?, 0);
        item.subtitle = if self.boolean()? { Some(self.text()?) } else { None };
        item.icon = self.optional_icon()?;
        item.action = self.short()?;
        let count = usize::from(self.byte()?);
        if count > MAX_ITEM_ACTIONS {
            return Err(Error::Count);
        }
        for _ in 0..count {
            let more = self.item_action()?;
            item.more.push(more)?;
        }
        item.fill = if self.boolean()? {
            Some(self.query_text()?)
        } else {
            None
        };
        if !item.valid() {
            return Err(Error::State);
        }
        Ok(item)
    }

    fn item_action(&mut self) -> Result<ItemAction, Error> {
        let label = self.text()?;
        let action = self.short()?;
        let then = match self.byte()? {
            0 => Then::Close,
            1 => Then::Stay,
            2 => Then::Fill,
            _ => return Err(Error::Tag),
        };
        let icon = self.action_icon()?;
        Ok(ItemAction {
            label,
            action,
            then,
            icon,
        })
    }

    fn action_icon(&mut self) -> Result<ActionIcon, Error> {
        Ok(match self.byte()? {
            0 => ActionIcon::Row,
            1 => ActionIcon::Copy,
            2 => ActionIcon::Edit,
            3 => ActionIcon::Delete,
            4 => ActionIcon::Custom(self.short()?),
            _ => return Err(Error::Tag),
        })
    }

    fn card(&mut self, card: &mut Option<Card>) -> Result<(), Error> {
        let title = self.text()?;
        let subtitle = if self.boolean()? { Some(self.text()?) } else { None };
        let app = if self.boolean()? { Some(self.text()?) } else { None };
        let card = card.insert(Card {
            title,
            subtitle,
            app,
            art: None,
            icon: None,
            action: None,
            scroll: None,
            swipe: None,
            graph: None,
            layout: CardLayout::Full,
            indicator: false,
        });
        if self.boolean()? {
            self.art(&mut card.art)?;
        }
        card.icon = self.optional_icon()?;
        card.action = self.action()?;
        card.scroll = self.scroll()?;
        card.swipe = self.swipe()?;
        card.graph = self.optional_graph()?;
        card.layout = self.card_layout()?;
        card.indicator = self.boolean()?;
        Ok(())
    }

    fn card_layout(&mut self) -> Result<CardLayout, Error> {
        match self.byte()? {
            0 => Ok(CardLayout::Full),
            1 => Ok(CardLayout::Compact),
            _ => Err(Error::Tag),
        }
    }

    fn art(&mut self, art: &mut Option<Art>) -> Result<(), Error> {
        let side = usize::from(self.byte()?);
        if !(1..=MAX_ART_SIDE).contains(&side) {
            return Err(Error::Count);
        }
        let rgb = self.take(side * side * 3)?;
        let art = art.insert(Art {
            side: side as u8,
            pixels: [0; ART_BYTES],
        });
        art.pixels[..rgb.len()].copy_from_slice(rgb);
        Ok(())
    }

    fn view_header(&mut self) -> Result<(Section, Number, bool), Error> {
        let section = Section::new(self.byte()?).ok_or(Error::Count)?;
        Ok((section, self.number()?, self.boolean()?))
    }

    fn environment(&mut self) -> Result<Environment, Error> {
        Ok(Environment {
            dark: self.boolean()?,
            accent: self.fixed()?,
            edge: match self.byte()? {
                0 => Edge::Bottom,
                1 => Edge::Left,
                2 => Edge::Right,
                _ => return Err(Error::Tag),
            },
            dpi: core::num::NonZeroU16::new(self.short()?).ok_or(Error::Number)?,
            language: self.text()?,
            reduced_motion: self.boolean()?,
        })
    }

    fn optional_short(&mut self) -> Result<Option<u16>, Error> {
        if self.boolean()? {
            Ok(Some(self.short()?))
        } else {
            Ok(None)
        }
    }

    fn tile_index(&mut self) -> Result<TileIndex, Error> {
        TileIndex::new(self.byte()?).ok_or(Error::Count)
    }

    fn tile_header(&mut self) -> Result<(TileIndex, Number, bool), Error> {
        let tile = self.tile_index()?;
        Ok((tile, self.number()?, self.boolean()?))
    }

    fn tile_state(&mut self) -> Result<TileState, Error> {
        Ok(match self.byte()? {
            0 => TileState::Off,
            1 => TileState::On,
            2 => TileState::Value(self.text()?),
            _ => return Err(Error::Tag),
        })
    }

    fn tile(&mut self) -> Result<Tile, Error> {
        Ok(Tile {
            icon: self.optional_icon()?,
            label: self.text()?,
            state: self.tile_state()?,
            action: self.optional_short()?,
            enabled: self.boolean()?,
        })
    }

    fn registration(&mut self) -> Result<IconRegistration<'a>, Error> {
        let id = self.short()?;
        let format = match self.byte()? {
            0 => IconFormat::Mask,
            1 => IconFormat::Rgba,
            _ => return Err(Error::Tag),
        };
        let side = usize::from(self.byte()?);
        if !(1..=MAX_ICON_SIDE).contains(&side) {
            return Err(Error::Count);
        }
        let pixels = self.take(side * side * format.channels())?;
        Ok(IconRegistration {
            id,
            side,
            format,
            pixels,
        })
    }

    fn view(&mut self, view: &mut Option<DockView>) -> Result<(), Error> {
        let view = view.insert(DockView {
            tooltip: self.text()?,
            card: None,
            buttons: Buttons::default(),
            menu: Menu::default(),
            hover: None,
            badge: None,
        });
        if self.boolean()? {
            self.card(&mut view.card)?;
        }
        let count = usize::from(self.byte()?);
        if count > MAX_BUTTONS || (count == 0 && view.card.is_none()) {
            return Err(Error::Count);
        }
        let mut graphs = 0;
        for _ in 0..count {
            let button = self.button()?;
            graphs += usize::from(button.graph.is_some());
            view.buttons.push(button)?;
        }
        if graphs > 1 {
            return Err(Error::Count);
        }
        let count = usize::from(self.byte()?);
        if count > MAX_MENU {
            return Err(Error::Count);
        }
        for _ in 0..count {
            view.menu.push(if self.boolean()? {
                MenuItem::Item {
                    label: self.text()?,
                    icon: self.optional_icon()?,
                    action: self.action()?.ok_or(Error::Tag)?,
                    checked: self.boolean()?,
                    disabled: self.boolean()?,
                }
            } else {
                MenuItem::Separator
            })?;
        }
        view.hover = if self.boolean()? {
            Some(self.hover_card()?)
        } else {
            None
        };
        view.badge = self.badge()?;
        Ok(())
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

    fn activation(&mut self, tag: u8, index: u8, id: Number, revision: Number, action: u16) -> Result<(), Error> {
        self.byte(tag)?;
        self.byte(index)?;
        self.number(id)?;
        self.number(revision)?;
        self.put(&action.to_le_bytes())
    }

    fn activation_reply(&mut self, tag: u8, index: u8, id: Number, accepted: bool) -> Result<(), Error> {
        self.byte(tag)?;
        self.byte(index)?;
        self.number(id)?;
        self.byte(u8::from(accepted))
    }

    fn text(&mut self, value: &str) -> Result<(), Error> {
        let bytes = value.as_bytes();
        let len = u16::try_from(bytes.len()).map_err(|_| Error::Length)?;
        self.put(&len.to_le_bytes())?;
        self.put(bytes)
    }

    fn setting_value(&mut self, value: &SettingValue) -> Result<(), Error> {
        match value {
            SettingValue::Toggle(value) => {
                self.byte(0)?;
                self.byte(u8::from(*value))
            }
            SettingValue::Number(value) => {
                self.byte(1)?;
                self.put(&value.to_le_bytes())
            }
            SettingValue::Text(value) => self.setting_text(2, value),
            SettingValue::Color(value) => self.setting_text(3, value),
            SettingValue::Path(value) => self.setting_text(4, value),
            SettingValue::Secret(value) => self.setting_text(5, value),
        }
    }

    fn setting_text(&mut self, tag: u8, value: &Text<MAX_SETTING_TEXT>) -> Result<(), Error> {
        self.byte(tag)?;
        self.text(value.as_str())
    }

    fn action(&mut self, action: Option<Action>) -> Result<(), Error> {
        match action {
            None => self.byte(0),
            Some(Action::OpenNow) => self.byte(1),
            Some(Action::Plugin(id)) => {
                self.byte(2)?;
                self.put(&id.to_le_bytes())
            }
            Some(Action::OpenLauncher) => self.byte(3),
            Some(Action::OpenApp(index)) => {
                self.byte(4)?;
                self.byte(index)
            }
        }
    }

    fn badge(&mut self, badge: Option<Badge>) -> Result<(), Error> {
        self.byte(u8::from(badge.is_some()))?;
        match badge {
            Some(Badge::Dot) => self.byte(0),
            Some(Badge::Count(count)) => {
                self.byte(1)?;
                self.put(&count.to_le_bytes())
            }
            None => Ok(()),
        }
    }

    fn button(&mut self, button: &Button) -> Result<(), Error> {
        self.icon(&button.icon)?;
        self.action(button.action)?;
        self.scroll(button.scroll)?;
        self.badge(button.badge)?;
        self.optional_graph(button.graph.as_ref())
    }

    fn hover_row(&mut self, row: &HoverRow) -> Result<(), Error> {
        match row {
            HoverRow::Text { label, value } => {
                self.byte(0)?;
                self.text(label.as_str())?;
                self.text(value.as_str())?;
            }
            HoverRow::IconText { icon, text } => {
                self.byte(1)?;
                self.icon(icon)?;
                self.text(text.as_str())?;
            }
            HoverRow::Progress { label, fraction } => {
                self.byte(2)?;
                self.text(label.as_str())?;
                self.put(&fraction.to_le_bytes())?;
            }
            HoverRow::Line { text } => {
                self.byte(3)?;
                self.text(text.as_str())?;
            }
            HoverRow::Timeline {
                position_ms,
                duration_ms,
                playing,
            } => {
                self.byte(4)?;
                self.put(&position_ms.to_le_bytes())?;
                self.put(&duration_ms.to_le_bytes())?;
                self.byte(u8::from(*playing))?;
            }
            HoverRow::Graph { label, value, graph } => {
                self.byte(5)?;
                self.text(label.as_str())?;
                self.text(value.as_str())?;
                self.graph(graph)?;
            }
        }
        Ok(())
    }

    fn graph(&mut self, graph: &Graph) -> Result<(), Error> {
        self.byte(graph.samples().len() as u8)?;
        self.put(graph.samples())
    }

    fn optional_graph(&mut self, graph: Option<&Graph>) -> Result<(), Error> {
        self.byte(u8::from(graph.is_some()))?;
        graph.map_or(Ok(()), |graph| self.graph(graph))
    }

    fn hover_card(&mut self, card: &HoverCard) -> Result<(), Error> {
        self.text(card.title.as_str())?;
        self.byte(card.rows().len() as u8)?;
        for row in card.rows() {
            self.hover_row(row)?;
        }
        Ok(())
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

    fn swipe(&mut self, swipe: Option<Swipe>) -> Result<(), Error> {
        self.byte(u8::from(swipe.is_some()))?;
        if let Some(swipe) = swipe {
            self.byte(match swipe.kind {
                SwipeKind::Tracks => 0,
                SwipeKind::Items => 1,
            })?;
            self.optional_short(swipe.previous)?;
            self.optional_short(swipe.next)?;
        }
        Ok(())
    }

    fn icon(&mut self, icon: &Icon) -> Result<(), Error> {
        match icon {
            Icon::Music => self.byte(0),
            Icon::Play => self.byte(1),
            Icon::Pause => self.byte(2),
            Icon::App(id) => {
                self.byte(3)?;
                self.text(id.as_str())
            }
            Icon::Previous => self.byte(4),
            Icon::Next => self.byte(5),
            Icon::Timer => self.byte(6),
            Icon::Game => self.byte(10),
            Icon::Note => self.byte(11),
            Icon::Label(label) => {
                self.byte(7)?;
                self.text(label.as_str())
            }
            Icon::Custom(id) | Icon::CustomAccent(id) => {
                self.byte(if matches!(icon, Icon::CustomAccent(_)) { 9 } else { 8 })?;
                self.put(&id.to_le_bytes())
            }
        }
    }

    fn optional_icon(&mut self, icon: Option<&Icon>) -> Result<(), Error> {
        self.byte(u8::from(icon.is_some()))?;
        icon.map_or(Ok(()), |icon| self.icon(icon))
    }

    fn launcher_item(&mut self, item: &LauncherItem) -> Result<(), Error> {
        if !item.valid() {
            return Err(Error::State);
        }
        self.text(item.title.as_str())?;
        self.optional(item.subtitle.as_ref().map(Text::as_str))?;
        self.optional_icon(item.icon.as_ref())?;
        self.put(&item.action.to_le_bytes())?;
        self.byte(item.more.len() as u8)?;
        for more in item.more.iter() {
            self.text(more.label.as_str())?;
            self.put(&more.action.to_le_bytes())?;
            self.byte(match more.then {
                Then::Close => 0,
                Then::Stay => 1,
                Then::Fill => 2,
            })?;
            match more.icon {
                ActionIcon::Row => self.byte(0)?,
                ActionIcon::Copy => self.byte(1)?,
                ActionIcon::Edit => self.byte(2)?,
                ActionIcon::Delete => self.byte(3)?,
                ActionIcon::Custom(id) => {
                    self.byte(4)?;
                    self.put(&id.to_le_bytes())?;
                }
            }
        }
        self.optional(item.fill.as_ref().map(Text::as_str))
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
        self.optional_icon(card.icon.as_ref())?;
        self.action(card.action)?;
        self.scroll(card.scroll)?;
        self.swipe(card.swipe)?;
        self.optional_graph(card.graph.as_ref())?;
        self.card_layout(card.layout)?;
        self.byte(u8::from(card.indicator))
    }

    fn card_layout(&mut self, layout: CardLayout) -> Result<(), Error> {
        self.byte(match layout {
            CardLayout::Full => 0,
            CardLayout::Compact => 1,
        })
    }

    fn view_header(&mut self, section: Section, revision: Number, present: bool) -> Result<(), Error> {
        self.byte(section.0)?;
        self.number(revision)?;
        self.byte(u8::from(present))
    }

    fn environment(&mut self, environment: &Environment) -> Result<(), Error> {
        self.byte(u8::from(environment.dark))?;
        self.put(&environment.accent)?;
        self.byte(match environment.edge {
            Edge::Bottom => 0,
            Edge::Left => 1,
            Edge::Right => 2,
        })?;
        self.put(&environment.dpi.get().to_le_bytes())?;
        self.text(environment.language.as_str())?;
        self.byte(u8::from(environment.reduced_motion))
    }

    fn clock_face(&mut self, face: &ClockFace) -> Result<(), Error> {
        if face.progress.is_some_and(|value| value > PROGRESS_STEPS) {
            return Err(Error::Number);
        }
        self.optional(face.text.as_ref().map(Text::as_str))?;
        self.optional(face.caption.as_ref().map(Text::as_str))?;
        self.optional_short(face.progress)?;
        self.byte(u8::from(face.attention))
    }

    fn clock_input(&mut self, input: ClockInput) -> Result<(), Error> {
        match input {
            ClockInput::Click => self.byte(0),
            ClockInput::Scroll(notches) => {
                self.byte(1)?;
                self.put(&notches.get().to_le_bytes())
            }
        }
    }

    fn optional_short(&mut self, value: Option<u16>) -> Result<(), Error> {
        self.byte(u8::from(value.is_some()))?;
        if let Some(value) = value {
            self.put(&value.to_le_bytes())?;
        }
        Ok(())
    }

    fn tile_header(&mut self, tile: TileIndex, revision: Number, present: bool) -> Result<(), Error> {
        self.byte(tile.0)?;
        self.number(revision)?;
        self.byte(u8::from(present))
    }

    fn tile(&mut self, tile: &Tile) -> Result<(), Error> {
        self.optional_icon(tile.icon.as_ref())?;
        self.text(tile.label.as_str())?;
        match &tile.state {
            TileState::Off => self.byte(0)?,
            TileState::On => self.byte(1)?,
            TileState::Value(value) => {
                self.byte(2)?;
                self.text(value.as_str())?;
            }
        }
        self.optional_short(tile.action)?;
        self.byte(u8::from(tile.enabled))
    }

    fn registration(&mut self, icon: IconRegistration<'_>) -> Result<(), Error> {
        self.put(&icon.id.to_le_bytes())?;
        self.byte(match icon.format {
            IconFormat::Mask => 0,
            IconFormat::Rgba => 1,
        })?;
        self.byte(icon.side as u8)?;
        self.put(icon.pixels)
    }

    fn view(&mut self, view: &DockView) -> Result<(), Error> {
        if view.parts() == 0 {
            return Err(Error::Count);
        }
        self.text(view.tooltip.as_str())?;
        self.byte(u8::from(view.card.is_some()))?;
        if let Some(card) = &view.card {
            self.card(card)?;
        }
        valid_button_graphs(view.buttons())?;
        self.byte(view.buttons().len() as u8)?;
        for button in view.buttons() {
            self.button(button)?;
        }
        self.byte(view.menu.len() as u8)?;
        for item in &*view.menu {
            match item {
                MenuItem::Separator => self.byte(0)?,
                MenuItem::Item {
                    label,
                    icon,
                    action,
                    checked,
                    disabled,
                } => {
                    self.byte(1)?;
                    self.text(label.as_str())?;
                    self.optional_icon(icon.as_ref())?;
                    self.action(Some(*action))?;
                    self.byte(u8::from(*checked))?;
                    self.byte(u8::from(*disabled))?;
                }
            }
        }
        self.byte(u8::from(view.hover.is_some()))?;
        if let Some(hover) = &view.hover {
            self.hover_card(hover)?;
        }
        self.badge(view.badge)
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(8)]
    fn environment_round_trip() {
        let edge: u8 = kani::any();
        kani::assume(edge < 3);
        let dpi: u16 = kani::any();
        kani::assume(dpi != 0);
        let environment = Environment {
            dark: kani::any(),
            accent: kani::any(),
            edge: [Edge::Bottom, Edge::Left, Edge::Right][edge as usize],
            dpi: core::num::NonZeroU16::new(dpi).unwrap(),
            language: Text::new("en").unwrap(),
            reduced_motion: kani::any(),
        };
        let mut bytes = [0; 12];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.environment(&environment).ok().unwrap();
        assert!(output.written == bytes.len());
        let mut input = Input(&bytes);
        let decoded = input.environment().ok().unwrap();
        assert!(decoded.dark == environment.dark);
        assert!(decoded.accent == environment.accent);
        assert!(decoded.edge == environment.edge);
        assert!(decoded.dpi == environment.dpi);
        assert!(decoded.language.as_str() == "en");
        assert!(decoded.reduced_motion == environment.reduced_motion && input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn register_icon_round_trip() {
        let id: u16 = kani::any();
        let pixel: [u8; 4] = kani::any();
        let format = if kani::any() {
            IconFormat::Rgba
        } else {
            IconFormat::Mask
        };
        let pixels = &pixel[..format.channels()];
        let mut bytes = [0; 8];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output
            .registration(IconRegistration {
                id,
                side: 1,
                format,
                pixels,
            })
            .ok()
            .unwrap();
        let written = output.written;
        assert!(written == 4 + pixels.len());
        let mut input = Input(&bytes[..written]);
        let decoded = input.registration().ok().unwrap();
        assert!(decoded.id == id && decoded.side == 1 && decoded.format == format);
        assert!(decoded.pixels == pixels && input.0.is_empty());
        let premultiplied = format == IconFormat::Mask || pixel[..3].iter().all(|channel| *channel <= pixel[3]);
        assert!(format.valid_pixels(pixels) == premultiplied);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn clock_face_round_trip() {
        let has_text = kani::any::<bool>();
        let has_caption = kani::any::<bool>();
        let progress = kani::any::<bool>().then(kani::any::<u16>);
        let attention = kani::any();
        let face = ClockFace {
            text: has_text.then(|| Text::new("t").unwrap()),
            caption: has_caption.then(|| Text::new("c").unwrap()),
            progress,
            attention,
        };
        let mut bytes = [0; 12];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        let result = output.clock_face(&face);
        if progress.is_some_and(|value| value > PROGRESS_STEPS) {
            assert!(result == Err(Error::Number));
            return;
        }
        assert!(result.is_ok());
        let written = output.written;
        let mut input = Input(&bytes[..written]);
        let decoded = input.clock_face().unwrap();
        assert!(decoded.text.as_ref().map(Text::as_str) == has_text.then_some("t"));
        assert!(decoded.caption.as_ref().map(Text::as_str) == has_caption.then_some("c"));
        assert!(decoded.progress == progress && decoded.attention == attention);
        assert!(input.0.is_empty());
    }

    #[kani::proof]
    fn clock_input_round_trip() {
        let input = core::num::NonZeroI16::new(kani::any()).map_or(ClockInput::Click, ClockInput::Scroll);
        let mut bytes = [0; 3];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.clock_input(input).unwrap();
        let written = output.written;
        let mut encoded = Input(&bytes[..written]);
        assert!(encoded.clock_input().unwrap() == input);
        assert!(encoded.0.is_empty());
    }

    /// Compares rows by their text, so Kani doesn't unwind a byte compare over
    /// each row's full fixed buffer.
    fn round_trip_hover_row<const N: usize>(row: &HoverRow) -> HoverRow {
        let mut bytes = [0; N];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.hover_row(row).ok().unwrap();
        assert_eq!(output.written, bytes.len());
        let mut input = Input(&bytes);
        let decoded = input.hover_row().ok().unwrap();
        assert!(input.0.is_empty());
        decoded
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn hover_row_round_trip() {
        let row = HoverRow::Text {
            label: Text::new("a").unwrap(),
            value: Text::new("b").unwrap(),
        };
        assert!(
            matches!(round_trip_hover_row::<7>(&row), HoverRow::Text { label, value }
            if label.as_str() == "a" && value.as_str() == "b")
        );
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn hover_icon_encode() {
        let row = HoverRow::IconText {
            icon: Icon::Music,
            text: Text::new("c").unwrap(),
        };
        let mut bytes = [0; 5];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.hover_row(&row).ok().unwrap();
        assert_eq!(output.written, bytes.len());
        let [tag, icon, length_low, length_high, label] = bytes;
        assert!(tag == 1 && icon == 0 && length_low == 1 && length_high == 0 && label == b'c');
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn hover_icon_decode() {
        let mut input = Input(&[1, 0, 1, 0, b'c']);
        let row = input.hover_row().ok().unwrap();
        assert!(matches!(row, HoverRow::IconText { icon: Icon::Music, text } if text.as_str() == "c"));
        assert!(input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn hover_progress_round_trip() {
        let fraction: u16 = kani::any();
        kani::assume(fraction <= PROGRESS_STEPS);
        let row = HoverRow::Progress {
            label: Text::new("d").unwrap(),
            fraction,
        };
        assert!(
            matches!(round_trip_hover_row::<6>(&row), HoverRow::Progress { label, fraction: decoded }
            if label.as_str() == "d" && decoded == fraction)
        );
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn hover_line_round_trip() {
        let row = HoverRow::Line {
            text: Text::new("e").unwrap(),
        };
        assert!(matches!(round_trip_hover_row::<4>(&row), HoverRow::Line { text } if text.as_str() == "e"));
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn hover_timeline_round_trip() {
        let position_ms: u32 = kani::any();
        let duration_ms: u32 = kani::any();
        kani::assume(duration_ms > 0 && position_ms <= duration_ms);
        let playing: bool = kani::any();
        let row = HoverRow::Timeline {
            position_ms,
            duration_ms,
            playing,
        };
        assert!(matches!(round_trip_hover_row::<10>(&row),
            HoverRow::Timeline { position_ms: pos, duration_ms: dur, playing: active }
                if pos == position_ms && dur == duration_ms && active == playing));
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn graph_round_trip() {
        let middle: u8 = kani::any();
        kani::assume(middle <= 100);
        let graph = Graph::new(&[0, middle, 100]).unwrap();
        let mut bytes = [0; GRAPH];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.graph(&graph).ok().unwrap();
        let written = output.written;
        assert!(written == 4);
        let mut input = Input(&bytes[..written]);
        let decoded = input.graph().ok().unwrap();
        assert!(decoded.samples() == graph.samples() && input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn hover_graph_round_trip() {
        let row = HoverRow::Graph {
            label: Text::new("a").unwrap(),
            value: Text::new("b").unwrap(),
            graph: Graph::new(&[1, 2, 3]).unwrap(),
        };
        assert!(matches!(
            round_trip_hover_row::<11>(&row),
            HoverRow::Graph { label, value, graph }
                if label.as_str() == "a" && value.as_str() == "b" && graph.samples() == [1, 2, 3]
        ));
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn card_graph_round_trip() {
        let last: u8 = kani::any();
        kani::assume(last <= 100);
        let graph = Graph::new(&[0, last]).unwrap();
        let mut bytes = [0; 1 + GRAPH];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.optional_graph(Some(&graph)).ok().unwrap();
        let written = output.written;
        let mut input = Input(&bytes[..written]);
        let decoded = input.optional_graph().ok().unwrap().unwrap();
        assert!(decoded.samples() == graph.samples() && input.0.is_empty());
    }

    // A whole card carries a 64-pixel art buffer, so its new trailing fields
    // are proved apart like the launcher items.
    #[kani::proof]
    #[kani::unwind(4)]
    fn card_layout_encode() {
        let layout = if kani::any() {
            CardLayout::Compact
        } else {
            CardLayout::Full
        };
        let indicator: bool = kani::any();
        let mut bytes = [0; 2];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.card_layout(layout).ok().unwrap();
        output.byte(u8::from(indicator)).ok().unwrap();
        assert!(output.written == bytes.len());
        assert!(bytes[0] == if layout == CardLayout::Compact { 1 } else { 0 });
        assert!(bytes[1] == u8::from(indicator));
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn card_layout_decode() {
        let layout_tag: u8 = kani::any();
        let indicator: u8 = kani::any();
        let mut input = Input(&[layout_tag, indicator]);
        match input.card_layout() {
            Ok(layout) => {
                assert!(layout_tag < 2);
                assert!(
                    layout
                        == if layout_tag == 0 {
                            CardLayout::Full
                        } else {
                            CardLayout::Compact
                        }
                );
                match input.boolean() {
                    Ok(flag) => assert!(indicator < 2 && flag == (indicator == 1) && input.0.is_empty()),
                    Err(error) => assert!(indicator > 1 && error == Error::Tag && input.0.is_empty()),
                }
            }
            Err(error) => assert!(layout_tag > 1 && error == Error::Tag && input.0.len() == 1),
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn card_swipe_encode() {
        let swipe = Swipe {
            previous: kani::any::<bool>().then(kani::any),
            next: kani::any::<bool>().then(kani::any),
            kind: if kani::any::<bool>() {
                SwipeKind::Tracks
            } else {
                SwipeKind::Items
            },
        };
        let mut bytes = [0; 8];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.swipe(Some(swipe)).ok().unwrap();
        let written = output.written;
        assert!(written == 4 + 2 * usize::from(swipe.previous.is_some()) + 2 * usize::from(swipe.next.is_some()));
        let mut at = 0;
        assert!(bytes[at] == 1);
        at += 1;
        assert!(bytes[at] == u8::from(swipe.kind == SwipeKind::Items));
        at += 1;
        for value in [swipe.previous, swipe.next] {
            assert!(bytes[at] == u8::from(value.is_some()));
            at += 1;
            if let Some(value) = value {
                assert!(u16::from_le_bytes([bytes[at], bytes[at + 1]]) == value);
                at += 2;
            }
        }
        assert!(at == written);
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn card_swipe_decode() {
        let flag: u8 = kani::any();
        let kind: u8 = kani::any();
        let previous: u16 = kani::any();
        let next: u16 = kani::any();
        let mut bytes = [0; 8];
        bytes[0] = flag;
        bytes[1] = kind;
        bytes[2] = 1;
        bytes[3..5].copy_from_slice(&previous.to_le_bytes());
        bytes[5] = 1;
        bytes[6..8].copy_from_slice(&next.to_le_bytes());
        let mut input = Input(&bytes);
        match input.swipe() {
            Ok(swipe) => {
                assert!(flag < 2);
                match swipe {
                    Some(swipe) => {
                        assert!(flag == 1 && kind < 2);
                        assert!(swipe.previous == Some(previous) && swipe.next == Some(next));
                        assert!(swipe.kind == if kind == 0 { SwipeKind::Tracks } else { SwipeKind::Items });
                        assert!(input.0.is_empty());
                    }
                    None => assert!(flag == 0 && input.0.len() == 7),
                }
            }
            Err(error) => assert!(error == Error::Tag && (flag > 1 || kind > 1)),
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn badge_round_trip() {
        let count: u16 = kani::any();
        let mut bytes = [0; 4];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.badge(Some(Badge::Count(count))).ok().unwrap();
        assert!(output.written == bytes.len());
        let mut input = Input(&bytes);
        assert!(input.badge() == Ok(Some(Badge::Count(count))) && input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_query_encode() {
        // The Query payload is tag 17, a number, then text. Writing it through
        // the same helpers avoids CBMC carrying the large route union; the
        // number codec itself is proven by initialized_round_trip.
        let mut bytes = [0; 13];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.byte(17).ok().unwrap();
        output.number(Number::new(7).unwrap()).ok().unwrap();
        output.text("ab").ok().unwrap();
        assert!(output.written == bytes.len());
        assert!(bytes[0] == 17);
        assert!(bytes[9] == 2 && bytes[10] == 0 && bytes[11] == b'a' && bytes[12] == b'b');
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_query_decode() {
        // Test the same field decoders used by decode_query without
        // constructing the full route union in CBMC.
        let bytes = [7, 0, 0, 0, 0, 0, 0, 0, 2, 0, b'a', b'b'];
        let mut input = Input(&bytes);
        assert!(input.number().ok().unwrap().get() == 7);
        let text = input.query_text().ok().unwrap();
        assert!(text.as_str() == "ab" && input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn launcher_empty_query_round_trip() {
        let id = Number::new(7).unwrap();
        let text = QueryText::new("").unwrap();
        let expected = [17, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut payload = [0; 11];
        let mut output = Output {
            bytes: &mut payload,
            written: 0,
        };
        output.byte(17).ok().unwrap();
        output.number(id).ok().unwrap();
        output.text(text.as_str()).ok().unwrap();
        assert!(output.written == payload.len());
        assert!(payload == expected);
        let mut input = Input(&expected[1..]);
        assert!(input.number() == Ok(id));
        let decoded = input.query_text().ok().unwrap();
        assert!(decoded.as_str().is_empty() && input.0.is_empty());
    }

    // Encoding and decoding are proved apart: together they exceed the
    // memory CI gives CBMC once an item carries row actions.
    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_item_encode() {
        let action: u16 = kani::any();
        let item = LauncherItem::new(Text::new("t").unwrap(), action);
        let mut bytes = [0; 9];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.launcher_item(&item).ok().unwrap();
        assert!(output.written == bytes.len());
        assert!(bytes[0] == 1 && bytes[1] == 0 && bytes[2] == b't' && bytes[3] == 0 && bytes[4] == 0);
        assert!(u16::from_le_bytes([bytes[5], bytes[6]]) == action);
        assert!(bytes[7] == 0 && bytes[8] == 0);
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_item_decode() {
        let action: u16 = kani::any();
        let mut bytes = [0; 9];
        bytes[..3].copy_from_slice(&[1, 0, b't']);
        bytes[5..7].copy_from_slice(&action.to_le_bytes());
        let mut input = Input(&bytes);
        let decoded = input.launcher_item().ok().unwrap();
        assert!(decoded.title.as_str() == "t" && decoded.subtitle.is_none() && decoded.icon.is_none());
        assert!(decoded.action == action && decoded.more.is_empty() && decoded.fill.is_none());
        assert!(input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_item_action_encode() {
        let action: u16 = kani::any();
        let mut item = LauncherItem::new(Text::new("t").unwrap(), 0);
        item.more
            .push(ItemAction {
                label: Text::new("e").unwrap(),
                action,
                then: Then::Fill,
                icon: ActionIcon::Edit,
            })
            .ok()
            .unwrap();
        item.fill = Some(QueryText::new("f").unwrap());
        let mut bytes = [0; 19];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.launcher_item(&item).ok().unwrap();
        assert!(output.written == bytes.len());
        assert!(bytes[7] == 1 && bytes[8] == 1 && bytes[9] == 0 && bytes[10] == b'e');
        assert!(u16::from_le_bytes([bytes[11], bytes[12]]) == action && bytes[13] == 2 && bytes[14] == 2);
        assert!(bytes[15] == 1 && bytes[16] == 1 && bytes[17] == 0 && bytes[18] == b'f');
    }

    // A whole item with actions is too large to decode under CBMC, so its
    // parts are proved here and the whole is covered by the wire tests.
    #[kani::proof]
    #[kani::unwind(16)]
    fn item_action_decode() {
        let action: u16 = kani::any();
        let tag: u8 = kani::any();
        let mut bytes = [0; 7];
        bytes[..3].copy_from_slice(&[1, 0, b'e']);
        bytes[3..5].copy_from_slice(&action.to_le_bytes());
        bytes[5] = tag;
        let mut input = Input(&bytes);
        match input.item_action() {
            Ok(decoded) => {
                assert!(tag < 3 && decoded.label.as_str() == "e" && decoded.action == action);
                assert!(decoded.then == [Then::Close, Then::Stay, Then::Fill][usize::from(tag)]);
                assert!(decoded.icon == ActionIcon::Row && input.0.is_empty());
            }
            Err(error) => assert!(tag >= 3 && error == Error::Tag),
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn action_icon_decode() {
        let tag: u8 = kani::any();
        let id: u16 = kani::any();
        let mut bytes = [0; 3];
        bytes[0] = tag;
        bytes[1..].copy_from_slice(&id.to_le_bytes());
        let mut input = Input(&bytes);
        match input.action_icon() {
            Ok(ActionIcon::Custom(decoded)) => assert!(tag == 4 && decoded == id && input.0.is_empty()),
            Ok(icon) => {
                let expected = [ActionIcon::Row, ActionIcon::Copy, ActionIcon::Edit, ActionIcon::Delete];
                assert!(tag < 4 && icon == expected[usize::from(tag)] && input.0.len() == 2);
            }
            Err(error) => assert!(tag > 4 && error == Error::Tag),
        }
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_item_fill_decode() {
        let action: u16 = kani::any();
        let mut bytes = [0; 12];
        bytes[..3].copy_from_slice(&[1, 0, b't']);
        bytes[5..7].copy_from_slice(&action.to_le_bytes());
        bytes[8..].copy_from_slice(&[1, 1, 0, b'f']);
        let mut input = Input(&bytes);
        let decoded = input.launcher_item().ok().unwrap();
        assert!(decoded.action == action && decoded.more.is_empty());
        assert!(decoded.fill.as_ref().is_some_and(|fill| fill.as_str() == "f") && input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_item_subtitle_encode() {
        let action: u16 = kani::any();
        let mut item = LauncherItem::new(Text::new("t").unwrap(), action);
        item.subtitle = Some(Text::new("s").unwrap());
        let mut bytes = [0; 12];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.launcher_item(&item).ok().unwrap();
        assert!(output.written == bytes.len());
        assert!(bytes[0] == 1 && bytes[1] == 0 && bytes[2] == b't');
        assert!(bytes[3] == 1 && bytes[4] == 1 && bytes[5] == 0 && bytes[6] == b's');
        assert!(bytes[7] == 0 && bytes[10] == 0 && bytes[11] == 0);
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_item_subtitle_decode() {
        let action: u16 = kani::any();
        let mut bytes = [0; 12];
        bytes[..3].copy_from_slice(&[1, 0, b't']);
        bytes[3..7].copy_from_slice(&[1, 1, 0, b's']);
        bytes[7] = 0;
        bytes[8..10].copy_from_slice(&action.to_le_bytes());
        let mut input = Input(&bytes);
        let decoded = input.launcher_item().ok().unwrap();
        assert!(decoded.title.as_str() == "t");
        assert!(decoded.subtitle.as_ref().is_some_and(|text| text.as_str() == "s"));
        assert!(decoded.icon.is_none() && decoded.action == action && input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_results_round_trip() {
        let raw: u64 = kani::any();
        kani::assume(raw != 0);
        let id = Number::new(raw).unwrap();
        let done: bool = kani::any();
        let message = Message::V01(Route::Results {
            id,
            done,
            items: LauncherItems::default(),
        });
        let mut bytes = [0; 16];
        let len = encode(&message, &mut bytes).ok().unwrap();
        assert!(len == bytes.len());
        assert!(bytes[4] == 1 && bytes[5] == 18);
        assert!(bytes[14] == u8::from(done) && bytes[15] == 0);
        // Decode a literal frame with no items.
        bytes[..6].copy_from_slice(&[12, 0, 0, 0, 1, 18]);
        bytes[6..14].copy_from_slice(&raw.to_le_bytes());
        bytes[14] = u8::from(done);
        bytes[15] = 0;
        let Message::V01(Route::Results {
            id: got,
            done: got_done,
            items,
        }) = decode(&bytes).ok().unwrap()
        else {
            unreachable!()
        };
        assert!(got.get() == raw && got_done == done && items.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn launcher_open_result_round_trip() {
        let raw: u64 = kani::any();
        kani::assume(raw != 0);
        let id = Number::new(raw).unwrap();
        let action: u16 = kani::any();
        let message = Message::V01(Route::OpenResult { id, action });
        let mut bytes = [0; 16];
        let len = encode(&message, &mut bytes).ok().unwrap();
        assert!(len == bytes.len());
        assert!(bytes[4] == 1 && bytes[5] == 19);
        let Message::V01(Route::OpenResult {
            id: got,
            action: got_action,
        }) = decode(&bytes).ok().unwrap()
        else {
            unreachable!()
        };
        assert!(got == id && got_action == action);
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn view_header_round_trip() {
        let index: u8 = kani::any();
        kani::assume((index as usize) < MAX_SECTIONS);
        let section = Section::new(index).unwrap();
        let revision: u64 = kani::any();
        kani::assume(revision != 0);
        let revision = Number::new(revision).unwrap();
        let present = kani::any();
        let mut bytes = [0; 10];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.view_header(section, revision, present).ok().unwrap();
        assert!(output.written == bytes.len());
        let mut input = Input(&bytes);
        assert!(input.view_header() == Ok((section, revision, present)) && input.0.is_empty());
    }

    fn setting_value_round_trip(value: SettingValue) {
        let mut bytes = [0; 10];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.setting_value(&value).ok().unwrap();
        let written = output.written;
        let mut input = Input(&bytes[..written]);
        let decoded = input.setting_value().ok().unwrap();
        assert!(input.0.is_empty());
        // Compare fields: whole values would compare the full 256-byte text
        // buffer and need a much larger unwind bound.
        match (&value, &decoded) {
            (SettingValue::Toggle(left), SettingValue::Toggle(right)) => assert!(left == right),
            (SettingValue::Number(left), SettingValue::Number(right)) => assert!(left == right),
            _ => assert!(value.as_text().is_some() && value.as_text() == decoded.as_text()),
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn setting_toggle_round_trip() {
        setting_value_round_trip(SettingValue::Toggle(kani::any()));
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn setting_number_round_trip() {
        setting_value_round_trip(SettingValue::Number(kani::any()));
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn setting_text_round_trip() {
        setting_value_round_trip(SettingValue::text("ab").unwrap());
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn setting_color_round_trip() {
        setting_value_round_trip(SettingValue::color("ab").unwrap());
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn setting_path_round_trip() {
        setting_value_round_trip(SettingValue::path("ab").unwrap());
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn setting_secret_round_trip() {
        setting_value_round_trip(SettingValue::secret("ab").unwrap());
    }

    // --- Now tiles and notifications ---

    #[kani::proof]
    #[kani::unwind(8)]
    fn tile_state_round_trip() {
        let case: u8 = kani::any();
        kani::assume(case < 3);
        let state = match case {
            0 => TileState::Off,
            1 => TileState::On,
            _ => TileState::Value(Text::new("12:30").unwrap()),
        };
        let mut bytes = [0; 8];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        match &state {
            TileState::Off => output.byte(0).ok().unwrap(),
            TileState::On => output.byte(1).ok().unwrap(),
            TileState::Value(value) => {
                output.byte(2).ok().unwrap();
                output.text(value.as_str()).ok().unwrap();
            }
        }
        let written = output.written;
        let mut input = Input(&bytes[..written]);
        let decoded = input.tile_state().ok().unwrap();
        // Compare the text by value, not the full fixed-size array.
        assert!(match (&decoded, &state) {
            (TileState::Off, TileState::Off) | (TileState::On, TileState::On) => true,
            (TileState::Value(a), TileState::Value(b)) => a.as_str() == b.as_str(),
            _ => false,
        });
        assert!(input.0.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn notify_fields_round_trip() {
        let action = if kani::any() { Some(kani::any()) } else { None };
        let mut bytes = [0; 16];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.text("Timer").ok().unwrap();
        output.text("Soon").ok().unwrap();
        output.optional_short(action).ok().unwrap();
        let written = output.written;
        assert!(written == 14 + 2 * usize::from(action.is_some()));
        let mut input = Input(&bytes[..written]);
        assert!(input.text::<MAX_TITLE>().ok().unwrap().as_str() == "Timer");
        assert!(input.text::<MAX_NOTICE>().ok().unwrap().as_str() == "Soon");
        assert!(input.optional_short().ok().unwrap() == action && input.0.is_empty());
    }

    // --- end Now tiles and notifications ---

    #[kani::proof]
    #[kani::unwind(8)]
    fn button_graph_round_trip() {
        let middle: u8 = kani::any();
        kani::assume(middle <= 100);
        let button = Button {
            icon: Icon::Music,
            action: None,
            scroll: None,
            badge: None,
            graph: Some(Graph::new(&[0, middle, 100]).unwrap()),
        };
        let mut bytes = [0; 16];
        let mut output = Output {
            bytes: &mut bytes,
            written: 0,
        };
        output.button(&button).ok().unwrap();
        let written = output.written;
        let mut input = Input(&bytes[..written]);
        let decoded = input.button().ok().unwrap();
        let graph = decoded.graph.unwrap();
        assert!(graph.samples().len() == 3 && graph.samples()[1] == middle);
        assert!(matches!(decoded.icon, Icon::Music) && decoded.action.is_none() && input.0.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(samples: &[u8]) -> Option<Graph> {
        Some(Graph::new(samples).unwrap())
    }

    #[test]
    fn a_view_allows_one_button_graph() {
        let mut buttons = Buttons::default();
        buttons
            .push(Button {
                graph: graph(&[10, 20]),
                ..Button::default()
            })
            .unwrap();
        buttons.push(Button::default()).unwrap();
        let view = DockView::new(Text::new("Tooltip").unwrap(), buttons, Menu::default()).unwrap();
        let message = Message::V01(Route::DockView {
            section: Section::FIRST,
            revision: Number::MIN,
            view: Some(view),
        });
        let mut frame = [0; HEADER + MAX_FRAME];
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(decode(&frame[..len]), Ok(message));
    }

    #[test]
    fn a_view_rejects_two_button_graphs() {
        let mut buttons = Buttons::default();
        buttons
            .push(Button {
                graph: graph(&[1]),
                ..Button::default()
            })
            .unwrap();
        buttons
            .push(Button {
                graph: graph(&[2]),
                ..Button::default()
            })
            .unwrap();
        assert_eq!(
            DockView::new(Text::new("Tooltip").unwrap(), buttons, Menu::default()).unwrap_err(),
            Error::Count
        );
    }

    #[test]
    fn decoding_rejects_two_button_graphs() {
        // Build a valid one-graph frame, then give the second button an empty graph.
        let mut buttons = Buttons::default();
        buttons
            .push(Button {
                graph: graph(&[1, 2]),
                ..Button::default()
            })
            .unwrap();
        buttons.push(Button::default()).unwrap();
        let view = DockView::new(Text::new("T").unwrap(), buttons, Menu::default()).unwrap();
        let message = Message::V01(Route::DockView {
            section: Section::FIRST,
            revision: Number::MIN,
            view: Some(view),
        });
        let mut frame = [0; HEADER + MAX_FRAME];
        let len = encode(&message, &mut frame).unwrap();
        // The second button's graph flag sits before the menu, hover and badge fields.
        let flag = len - 4;
        assert_eq!(frame[flag], 0);
        frame[flag] = 1;
        frame.copy_within(len - 3..len, len - 2);
        frame[len - 3] = 0;
        let len = len + 1;
        frame[..HEADER].copy_from_slice(&((len - HEADER) as u32).to_le_bytes());
        assert_eq!(decode(&frame[..len]), Err(Error::Count));
    }
}

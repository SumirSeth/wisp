use core::num::{NonZeroI16, NonZeroU16};
use proptest::prelude::*;
use wisp_plugin_api::*;

fn number() -> impl Strategy<Value = Number> {
    (1..=u64::MAX).prop_map(|num| Number::new(num).unwrap())
}

fn text<const N: usize>() -> impl Strategy<Value = Text<N>> {
    // Cover the complete byte-length range, plus multilingual Unicode text.
    prop_oneof![
        proptest::collection::vec(0x20..=0x7E_u8, 1..=N).prop_map(|bytes| String::from_utf8(bytes).unwrap()),
        "[a-z?-????]{1,8}",
    ]
    .prop_filter_map("bounded printable text", |value| Text::new(&value).ok())
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        Just(Action::OpenNow),
        Just(Action::OpenLauncher),
        any::<u16>().prop_map(Action::Plugin),
        any::<u8>().prop_map(Action::OpenApp),
    ]
}

fn art() -> impl Strategy<Value = Art> {
    (1..=6_usize).prop_flat_map(|side| {
        proptest::collection::vec(any::<u8>(), side * side * 3).prop_map(move |rgb| Art::new(side, &rgb).unwrap())
    })
}

fn graph() -> impl Strategy<Value = Graph> {
    proptest::collection::vec(0..=100_u8, 0..=MAX_GRAPH_SAMPLES).prop_map(|samples| Graph::new(&samples).unwrap())
}

fn swipe() -> impl Strategy<Value = Swipe> {
    (
        proptest::option::of(any::<u16>()),
        proptest::option::of(any::<u16>()),
        prop_oneof![Just(SwipeKind::Tracks), Just(SwipeKind::Items)],
    )
        .prop_map(|(previous, next, kind)| Swipe { previous, next, kind })
}

fn card() -> impl Strategy<Value = Card> {
    (
        text(),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(art()),
        proptest::option::of(icon()),
        proptest::option::of(action()),
        proptest::option::of(any::<u16>()),
        proptest::option::of(swipe()),
        proptest::option::of(graph()),
        prop_oneof![Just(CardLayout::Full), Just(CardLayout::Compact)],
        any::<bool>(),
    )
        .prop_map(
            |(title, subtitle, app, art, icon, action, scroll, swipe, graph, layout, indicator)| Card {
                title,
                subtitle,
                app,
                art,
                icon,
                action,
                scroll,
                swipe,
                graph,
                layout,
                indicator,
            },
        )
}

fn icon() -> impl Strategy<Value = Icon> {
    prop_oneof![
        Just(Icon::Music),
        Just(Icon::Play),
        Just(Icon::Pause),
        Just(Icon::Previous),
        Just(Icon::Next),
        Just(Icon::Timer),
        Just(Icon::Game),
        Just(Icon::Note),
        any::<u16>().prop_map(Icon::Custom),
        any::<u16>().prop_map(Icon::CustomAccent),
        text().prop_map(Icon::Label),
        text().prop_map(Icon::App)
    ]
}

fn badge() -> impl Strategy<Value = Badge> {
    prop_oneof![Just(Badge::Dot), any::<u16>().prop_map(Badge::Count)]
}

fn timeline() -> impl Strategy<Value = (u32, u32, bool)> {
    (1..=u32::MAX).prop_flat_map(|duration_ms| {
        (0..=duration_ms, any::<bool>()).prop_map(move |(position_ms, playing)| (position_ms, duration_ms, playing))
    })
}

fn hover_row() -> impl Strategy<Value = HoverRow> {
    prop_oneof![
        (text(), text()).prop_map(|(label, value)| HoverRow::Text { label, value }),
        (icon(), text()).prop_map(|(icon, text)| HoverRow::IconText { icon, text }),
        (text(), 0..=PROGRESS_STEPS).prop_map(|(label, fraction)| HoverRow::Progress { label, fraction }),
        text().prop_map(|text| HoverRow::Line { text }),
        timeline().prop_map(|(position_ms, duration_ms, playing)| HoverRow::Timeline {
            position_ms,
            duration_ms,
            playing,
        }),
        (text(), text(), graph()).prop_map(|(label, value, graph)| HoverRow::Graph { label, value, graph }),
    ]
}

fn hover() -> impl Strategy<Value = HoverCard> {
    (text(), proptest::collection::vec(hover_row(), 0..=MAX_HOVER_ROWS)).prop_map(|(title, rows)| {
        let mut card = HoverCard::new(title);
        for row in rows {
            card.push(row).unwrap();
        }
        card
    })
}

fn view() -> impl Strategy<Value = DockView> {
    let button = (
        icon(),
        proptest::option::of(action()),
        proptest::option::of(any::<u16>()),
        proptest::option::of(badge()),
    )
        .prop_map(|(icon, action, scroll, badge)| Button {
            icon,
            action,
            scroll,
            badge,
            graph: None,
        });
    let item = prop_oneof![
        Just(MenuItem::Separator),
        (
            text(),
            proptest::option::of(icon()),
            action(),
            any::<bool>(),
            any::<bool>()
        )
            .prop_map(|(label, icon, action, checked, disabled)| MenuItem::Item {
                label,
                icon,
                action,
                checked,
                disabled
            }),
    ];
    (
        text(),
        proptest::option::of(card()),
        proptest::collection::vec(button, 1..=MAX_BUTTONS),
        proptest::collection::vec(item, 0..=MAX_MENU),
        proptest::option::of(hover()),
        proptest::option::of(badge()),
        // A view may carry one graph, on any one of its buttons.
        proptest::option::of((0..MAX_BUTTONS, graph())),
    )
        .prop_map(|(tooltip, card, mut buttons, menu, hover, badge, button_graph)| {
            let mut buttons_list = Buttons::default();
            let mut menu_list = Menu::default();
            if let Some((index, graph)) = button_graph {
                let slot = index % buttons.len();
                buttons[slot].graph = Some(graph);
            }
            for button in buttons {
                buttons_list.push(button).unwrap();
            }
            for item in menu {
                menu_list.push(item).unwrap();
            }
            let mut view = DockView::new(tooltip, buttons_list, menu_list).unwrap();
            view.card = card;
            view.hover = hover;
            view.badge = badge;
            view
        })
}

fn settings() -> impl Strategy<Value = Settings> {
    let text = || {
        proptest::collection::vec(0x20..=0x7e_u8, 0..=MAX_SETTING_TEXT)
            .prop_map(|bytes| core::str::from_utf8(&bytes).unwrap().to_owned())
    };
    let value = prop_oneof![
        any::<bool>().prop_map(SettingValue::Toggle),
        any::<i64>().prop_map(SettingValue::Number),
        text().prop_map(|text| SettingValue::text(&text).unwrap()),
        text().prop_map(|text| SettingValue::color(&text).unwrap()),
        text().prop_map(|text| SettingValue::path(&text).unwrap()),
        text().prop_map(|text| SettingValue::secret(&text).unwrap()),
    ];
    proptest::collection::btree_map("[a-z0-9-]{1,32}", value, 0..=MAX_SETTINGS).prop_map(|values| {
        let mut settings = Settings::default();
        for (key, value) in values {
            settings.push(&key, value).unwrap();
        }
        settings
    })
}

fn section() -> impl Strategy<Value = Section> {
    (0..MAX_SECTIONS as u8).prop_map(|index| Section::new(index).unwrap())
}

fn tile_index() -> impl Strategy<Value = TileIndex> {
    (0..MAX_TILES as u8).prop_map(|index| TileIndex::new(index).unwrap())
}

fn tile_state() -> impl Strategy<Value = TileState> {
    prop_oneof![
        Just(TileState::Off),
        Just(TileState::On),
        text().prop_map(TileState::Value)
    ]
}

fn tile() -> impl Strategy<Value = Tile> {
    (
        proptest::option::of(icon()),
        text(),
        tile_state(),
        proptest::option::of(any::<u16>()),
        any::<bool>(),
    )
        .prop_map(|(icon, label, state, action, enabled)| Tile {
            icon,
            label,
            state,
            action,
            enabled,
        })
}

// Launcher strategies.
fn launcher_item() -> impl Strategy<Value = LauncherItem> {
    (
        text::<MAX_LAUNCHER_TITLE>(),
        proptest::option::of(text::<MAX_LAUNCHER_SUBTITLE>()),
        proptest::option::of(icon()),
        any::<u16>(),
    )
        .prop_map(|(title, subtitle, icon, action)| {
            let mut item = LauncherItem::new(title, action);
            item.subtitle = subtitle;
            item.icon = icon;
            item
        })
        .prop_flat_map(|item| {
            (
                proptest::collection::vec(item_action(), 0..=MAX_ITEM_ACTIONS),
                proptest::option::of(text::<MAX_QUERY>().prop_map(|text| QueryText::new(text.as_str()).unwrap())),
            )
                .prop_map(move |(more, fill)| {
                    let mut item = item.clone();
                    for action in more {
                        item.more.push(action).unwrap();
                    }
                    item.fill = fill;
                    if !item.valid() {
                        item.fill = Some(QueryText::new("").unwrap());
                    }
                    item
                })
        })
}

fn item_action() -> impl Strategy<Value = ItemAction> {
    (
        text::<MAX_ACTION_LABEL>(),
        any::<u16>(),
        prop_oneof![Just(Then::Close), Just(Then::Stay), Just(Then::Fill)],
        prop_oneof![
            Just(ActionIcon::Row),
            Just(ActionIcon::Copy),
            Just(ActionIcon::Edit),
            Just(ActionIcon::Delete),
            any::<u16>().prop_map(ActionIcon::Custom),
        ],
    )
        .prop_map(|(label, action, then, icon)| ItemAction {
            label,
            action,
            then,
            icon,
        })
}

/// A launcher row with every field at its widest.
fn widest_launcher_item() -> LauncherItem {
    let mut item = LauncherItem::new(Text::new(&"t".repeat(MAX_LAUNCHER_TITLE)).unwrap(), u16::MAX);
    item.subtitle = Some(Text::new(&"s".repeat(MAX_LAUNCHER_SUBTITLE)).unwrap());
    item.icon = Some(Icon::App(Text::new(&"a".repeat(MAX_APP_ID)).unwrap()));
    for _ in 0..MAX_ITEM_ACTIONS {
        item.more
            .push(ItemAction {
                label: Text::new(&"l".repeat(MAX_ACTION_LABEL)).unwrap(),
                action: u16::MAX,
                then: Then::Fill,
                icon: ActionIcon::Custom(u16::MAX),
            })
            .unwrap();
    }
    item.fill = Some(QueryText::new(&"f".repeat(MAX_QUERY)).unwrap());
    item
}

#[test]
fn a_fill_action_needs_fill_text() {
    let mut item = LauncherItem::new(Text::new("t").unwrap(), 1);
    item.more
        .push(ItemAction {
            label: Text::new("Edit").unwrap(),
            action: 2,
            then: Then::Fill,
            icon: ActionIcon::Edit,
        })
        .unwrap();
    let mut items = LauncherItems::default();
    items.push(item).unwrap();
    let message = Message::V01(Route::Results {
        id: Number::MIN,
        done: true,
        items,
    });
    let mut frame = [0; HEADER + MAX_FRAME];
    assert_eq!(encode(&message, &mut frame), Err(Error::State));
}

fn launcher_items() -> impl Strategy<Value = LauncherItems> {
    proptest::collection::vec(launcher_item(), 0..=MAX_LAUNCHER_ITEMS).prop_map(|items| {
        let mut list = LauncherItems::default();
        for item in items {
            list.push(item).unwrap();
        }
        list
    })
}

fn icon_image() -> impl Strategy<Value = IconImage> {
    (1..=MAX_ICON_SIDE, any::<bool>()).prop_flat_map(|(side, color)| {
        proptest::collection::vec(any::<[u8; 4]>(), side * side).prop_map(move |pixels| {
            if color {
                let bytes: Vec<_> = pixels
                    .into_iter()
                    .flat_map(|[r, g, b, a]| [r.min(a), g.min(a), b.min(a), a])
                    .collect();
                IconImage::new(side, IconFormat::Rgba, &bytes).unwrap()
            } else {
                let bytes: Vec<_> = pixels.into_iter().map(|pixel| pixel[3]).collect();
                IconImage::new(side, IconFormat::Mask, &bytes).unwrap()
            }
        })
    })
}

fn route() -> impl Strategy<Value = Route> {
    prop_oneof![
        settings().prop_map(Route::Settings),
        (any::<u16>(), icon_image()).prop_map(|(id, image)| Route::RegisterIcon { id, image }),
        (
            any::<bool>(),
            any::<[u8; 3]>(),
            0..3_usize,
            1..=u16::MAX,
            text(),
            any::<bool>()
        )
            .prop_map(
                |(dark, accent, edge, dpi, language, reduced_motion)| Route::Environment(Environment {
                    dark,
                    accent,
                    edge: [Edge::Bottom, Edge::Left, Edge::Right][edge],
                    dpi: NonZeroU16::new(dpi).unwrap(),
                    language,
                    reduced_motion,
                })
            ),
        (number(), "[a-z][a-z0-9]{0,12}@[a-z][a-z0-9]{0,12}").prop_map(|(id, plugin)| Route::Initialize {
            id,
            plugin: PluginId::parse(&plugin).unwrap()
        }),
        number().prop_map(|id| Route::Initialized { id }),
        (section(), number(), proptest::option::of(view())).prop_map(|(section, revision, view)| Route::DockView {
            section,
            revision,
            view
        }),
        (section(), number(), number(), any::<u16>()).prop_map(|(section, id, revision, action)| Route::Activate {
            section,
            id,
            revision,
            action
        }),
        (section(), number(), any::<bool>()).prop_map(|(section, id, accepted)| Route::Activated {
            section,
            id,
            accepted
        }),
        (
            section(),
            number(),
            number(),
            any::<u16>(),
            any::<i16>().prop_filter_map("nonzero notches", NonZeroI16::new)
        )
            .prop_map(|(section, id, revision, action, notches)| Route::Scroll {
                section,
                id,
                revision,
                action,
                notches
            }),
        (section(), any::<bool>()).prop_map(|(section, active)| Route::Attention { section, active }),
        (number(), any::<u8>()).prop_map(|(id, shortcut)| Route::Shortcut { id, shortcut }),
        number().prop_map(|id| Route::ShortcutDone { id }),
        (tile_index(), number(), proptest::option::of(tile())).prop_map(|(tile, revision, view)| Route::TileView {
            tile,
            revision,
            view
        }),
        (tile_index(), number(), number(), any::<u16>()).prop_map(|(tile, id, revision, action)| Route::TileActivate {
            tile,
            id,
            revision,
            action
        }),
        (tile_index(), number(), any::<bool>()).prop_map(|(tile, id, accepted)| Route::TileActivated {
            tile,
            id,
            accepted
        }),
        (text(), text(), proptest::option::of(any::<u16>())).prop_map(|(title, body, action)| Route::Notify {
            title,
            body,
            action
        }),
        // Launcher routes.
        (
            number(),
            prop_oneof![
                Just(QueryText::new("").unwrap()),
                text::<MAX_QUERY>().prop_map(|text| QueryText::new(text.as_str()).unwrap()),
            ]
        )
            .prop_map(|(id, text)| Route::Query { id, text }),
        (number(), any::<bool>(), launcher_items()).prop_map(|(id, done, items)| Route::Results { id, done, items }),
        (number(), any::<u16>()).prop_map(|(id, action)| Route::OpenResult { id, action }),
        (
            number(),
            proptest::option::of(
                (
                    proptest::option::of(text()),
                    proptest::option::of(text()),
                    proptest::option::of(0..=PROGRESS_STEPS),
                    any::<bool>(),
                )
                    .prop_map(|(text, caption, progress, attention)| ClockFace {
                        text,
                        caption,
                        progress,
                        attention
                    })
            )
        )
            .prop_map(|(revision, face)| Route::ClockView { revision, face }),
        (
            number(),
            prop_oneof![
                Just(ClockInput::Click),
                any::<i16>()
                    .prop_filter_map("nonzero notches", NonZeroI16::new)
                    .prop_map(ClockInput::Scroll),
            ]
        )
            .prop_map(|(id, input)| Route::ClockActivate { id, input }),
        (number(), any::<bool>()).prop_map(|(id, accepted)| Route::ClockActivated { id, accepted }),
    ]
}

proptest! {
    #[test]
    fn versioned_messages_round_trip(route in route()) {
        let message = Message::V01(route);
        let mut bytes = [0; HEADER + MAX_FRAME];
        let len = encode(&message, &mut bytes).unwrap();
        prop_assert_eq!(&decode(&bytes[..len]).unwrap(), &message);
        prop_assert!(decode(&bytes[..len - 1]).is_err());
        prop_assert!(encode(&message, &mut bytes[..len - 1]).is_err());
    }

    #[test]
    fn accepted_bytes_have_one_representation(payload in proptest::collection::vec(any::<u8>(), 2..=MAX_FRAME + 16)) {
        let mut bytes = (payload.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(&payload);
        if let Ok(message) = decode(&bytes) {
            let mut answer = [0; HEADER + MAX_FRAME];
            let len = encode(&message, &mut answer).unwrap();
            prop_assert_eq!(bytes, &answer[..len]);
        }
    }
}

fn full_dock_view() -> DockView {
    let mut buttons = Buttons::default();
    let mut menu = Menu::default();
    for index in 0..MAX_BUTTONS {
        buttons
            .push(Button {
                icon: Icon::App(Text::new(&"a".repeat(MAX_APP_ID)).unwrap()),
                action: Some(Action::Plugin(u16::MAX)),
                scroll: Some(u16::MAX),
                badge: Some(Badge::Count(u16::MAX)),
                // Only one button may carry a graph.
                graph: (index == 0).then(|| Graph::new(&[100; MAX_GRAPH_SAMPLES]).unwrap()),
            })
            .unwrap();
    }
    for _ in 0..MAX_MENU {
        menu.push(MenuItem::Item {
            label: Text::new(&"b".repeat(MAX_LABEL)).unwrap(),
            icon: Some(Icon::App(Text::new(&"i".repeat(MAX_APP_ID)).unwrap())),
            action: Action::Plugin(u16::MAX),
            checked: true,
            disabled: true,
        })
        .unwrap();
    }
    let mut view = DockView::new(Text::new(&"c".repeat(MAX_TOOLTIP)).unwrap(), buttons, menu).unwrap();
    let title = || Text::new(&"d".repeat(MAX_TITLE)).unwrap();
    // Build the image bytes on the heap: the fixed-size temporary would cost
    // more stack than the routes need.
    let rgb = vec![7; MAX_ART_SIDE * MAX_ART_SIDE * 3];
    view.card = Some(Card {
        title: title(),
        subtitle: Some(title()),
        app: Some(Text::new(&"e".repeat(MAX_APP_ID)).unwrap()),
        art: Some(Art::new(MAX_ART_SIDE, &rgb).unwrap()),
        icon: Some(Icon::App(Text::new(&"i".repeat(MAX_APP_ID)).unwrap())),
        action: Some(Action::Plugin(u16::MAX)),
        scroll: Some(u16::MAX),
        swipe: Some(Swipe {
            previous: Some(u16::MAX),
            next: Some(u16::MAX),
            kind: SwipeKind::Items,
        }),
        graph: Some(Graph::new(&[100; MAX_GRAPH_SAMPLES]).unwrap()),
        layout: CardLayout::Compact,
        indicator: true,
    });
    let mut hover = HoverCard::new(Text::new(&"h".repeat(MAX_LABEL)).unwrap());
    for _ in 0..MAX_HOVER_ROWS {
        hover
            .push(HoverRow::IconText {
                icon: Icon::App(Text::new(&"i".repeat(MAX_APP_ID)).unwrap()),
                text: Text::new(&"j".repeat(MAX_LABEL)).unwrap(),
            })
            .unwrap();
    }
    view.hover = Some(hover);
    view.badge = Some(Badge::Count(u16::MAX));
    view
}

#[test]
fn exact_frame_limit_includes_a_full_dock_view() {
    let message = Message::V01(Route::DockView {
        section: Section::FIRST,
        revision: Number::MAX,
        view: Some(full_dock_view()),
    });
    let mut frame = [0; HEADER + MAX_FRAME];
    assert_eq!(encode(&message, &mut frame).unwrap(), frame.len());
    assert_eq!(decode(&frame).unwrap(), message);
    frame[HEADER] += 1;
    assert_eq!(decode(&frame), Err(Error::Version));
}

#[test]
fn every_route_fits_on_a_one_megabyte_stack() {
    use wisp_plugin_api::lifecycle::{Host, HostEvent, Plugin, PluginEvent, Revision};

    const GENERATION: u64 = 1;
    const UNTIL: u64 = 100;

    fn round_trip(message: &Message) -> Message {
        // The frame buffer is a fixed caller buffer, not part of a route. Keep
        // it off the stack so this measures route handling.
        let mut frame = vec![0; HEADER + MAX_FRAME];
        let len = encode(message, &mut frame).unwrap();
        let decoded = decode(&frame[..len]).unwrap();
        assert_eq!(&decoded, message);
        decoded
    }

    fn receive_host(host: &mut Host, message: &Message) -> HostEvent {
        host.received(GENERATION, 0, round_trip(message)).unwrap()
    }

    fn receive_plugin(plugin: &mut Plugin, id: PluginId, message: &Message) -> PluginEvent {
        plugin.received(0, UNTIL, id.as_str(), round_trip(message)).unwrap()
    }

    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| {
            let id = PluginId::parse(&format!("{}@b", "a".repeat(MAX_ID - 2))).unwrap();
            let mut host = Host::starting(GENERATION, UNTIL, true);
            let mut plugin = Plugin::connected(UNTIL);

            let init = host.connected(0, id).unwrap();
            assert!(matches!(
                receive_plugin(&mut plugin, id, &init),
                PluginEvent::Initialize(Number::MIN)
            ));
            let initialized = plugin.reply(0, Number::MIN, true).unwrap();
            assert!(matches!(receive_host(&mut host, &initialized), HostEvent::Initialized));
            let view = plugin.view(Some(full_dock_view())).unwrap();
            let HostEvent::View(revision, Some(_)) = receive_host(&mut host, &view) else {
                panic!("expected a dock view");
            };

            dock_routes(&mut host, &mut plugin, id, revision);
            notification_routes(&mut host, &mut plugin, id);
            update_routes(&mut host, &mut plugin, id);
            tile_routes(&mut host, &mut plugin, id);
            launcher_routes(&mut host, &mut plugin, id);
            clock_routes(&mut host, &mut plugin, id);
        })
        .unwrap()
        .join()
        .unwrap();

    fn clock_routes(host: &mut Host, plugin: &mut Plugin, plugin_id: PluginId) {
        assert!(host.clock_activate(ClockInput::Click, 0, UNTIL).unwrap().is_none());
        let face = ClockFace {
            text: Some(Text::new(&"8".repeat(MAX_CLOCK_TEXT)).unwrap()),
            caption: Some(Text::new(&"x".repeat(MAX_CLOCK_CAPTION)).unwrap()),
            progress: Some(PROGRESS_STEPS),
            attention: true,
        };
        let view = plugin.clock_view(Some(face.clone())).unwrap();
        assert!(matches!(receive_host(host, &view), HostEvent::Clock(Some(got)) if got == face));
        assert!(matches!(
            host.received(GENERATION, 0, round_trip(&view)),
            Err(Error::State)
        ));
        let clear = plugin.clock_view(None).unwrap();
        assert!(matches!(receive_host(host, &clear), HostEvent::Clock(None)));

        for input in [ClockInput::Click, ClockInput::Scroll(NonZeroI16::MIN)] {
            let activate = host.clock_activate(input, 0, UNTIL).unwrap().unwrap();
            let PluginEvent::ClockActivate { id, input: got } = receive_plugin(plugin, plugin_id, &activate) else {
                panic!("expected clock activation");
            };
            assert_eq!(got, input);
            assert!(host.clock_activate(input, 0, UNTIL).unwrap().is_none());
            assert!(matches!(
                host.received(GENERATION, 0, Message::V01(Route::ShortcutDone { id })),
                Err(Error::State)
            ));
            let reply = plugin.reply(0, id, true).unwrap();
            assert!(
                matches!(receive_host(host, &reply), HostEvent::Replied(lifecycle::Disposition::Replied(got)) if got == id)
            );
        }
    }

    fn dock_routes(host: &mut Host, plugin: &mut Plugin, id: PluginId, revision: Revision) {
        let activate = host.activate(revision, u16::MAX, 0, UNTIL).unwrap().unwrap();
        let PluginEvent::Activate {
            id: request,
            current: true,
            ..
        } = receive_plugin(plugin, id, &activate)
        else {
            panic!("expected an activation");
        };
        let reply = plugin.reply(0, request, true).unwrap();
        assert!(matches!(receive_host(host, &reply), HostEvent::Replied(_)));

        let notches = NonZeroI16::new(i16::MIN).unwrap();
        let scroll = host.scroll(revision, u16::MAX, notches, 0, UNTIL).unwrap().unwrap();
        let PluginEvent::Scroll {
            id: request,
            current: true,
            ..
        } = receive_plugin(plugin, id, &scroll)
        else {
            panic!("expected a scroll");
        };
        let reply = plugin.reply(0, request, true).unwrap();
        assert!(matches!(receive_host(host, &reply), HostEvent::Replied(_)));
        assert!(matches!(
            receive_host(host, &plugin.attention(true).unwrap().unwrap()),
            HostEvent::Attention(_, true)
        ));

        let shortcut = host.shortcut(u8::MAX, 0, UNTIL).unwrap().unwrap();
        let PluginEvent::Shortcut { id: request, .. } = receive_plugin(plugin, id, &shortcut) else {
            panic!("expected a shortcut");
        };
        assert_eq!(plugin.reply(0, request, true), Err(Error::State));
        let reply = plugin.shortcut_reply(0, request).unwrap();
        assert!(matches!(receive_host(host, &reply), HostEvent::Replied(_)));
    }

    fn notification_routes(host: &mut Host, plugin: &mut Plugin, id: PluginId) {
        let activation = host.notification_activate(918, 0, UNTIL).unwrap().unwrap();
        let PluginEvent::NotificationActivate {
            id: request,
            action: 918,
        } = receive_plugin(plugin, id, &activation)
        else {
            panic!("expected a notification activation");
        };
        let reply = plugin.reply(0, request, true).unwrap();
        assert!(matches!(receive_host(host, &reply), HostEvent::Replied(_)));
    }

    fn update_routes(host: &mut Host, plugin: &mut Plugin, id: PluginId) {
        let mut settings = Settings::default();
        for i in 0..MAX_SETTINGS {
            let key = format!("{}{:02}", "a".repeat(MAX_SETTING_KEY - 2), i);
            let value = SettingValue::text(&"s".repeat(MAX_SETTING_TEXT)).unwrap();
            settings.push(&key, value).unwrap();
        }
        assert!(matches!(
            receive_plugin(plugin, id, &Message::V01(Route::Settings(settings))),
            PluginEvent::Settings(_)
        ));
        let environment = Environment {
            dark: true,
            accent: [u8::MAX; 3],
            edge: Edge::Right,
            dpi: NonZeroU16::MAX,
            language: Text::new(&"e".repeat(MAX_LANGUAGE)).unwrap(),
            reduced_motion: true,
        };
        assert!(matches!(
            receive_plugin(plugin, id, &Message::V01(Route::Environment(environment))),
            PluginEvent::Environment(_)
        ));

        let pixels = [7; MAX_ICON_SIDE * MAX_ICON_SIDE * 4];
        let image = IconImage::new(MAX_ICON_SIDE, IconFormat::Rgba, &pixels).unwrap();
        let icon = plugin.register_icon(u16::MAX, image).unwrap();
        assert!(matches!(receive_host(host, &icon), HostEvent::RegisterIcon(..)));
    }

    fn tile_routes(host: &mut Host, plugin: &mut Plugin, id: PluginId) {
        let tile = Tile {
            icon: Some(Icon::App(Text::new(&"a".repeat(MAX_APP_ID)).unwrap())),
            label: Text::new(&"l".repeat(MAX_LABEL)).unwrap(),
            state: TileState::Value(Text::new(&"v".repeat(MAX_TILE_TEXT)).unwrap()),
            action: Some(u16::MAX),
            enabled: true,
        };
        let message = plugin.tile_view(TileIndex::FIRST, Some(tile)).unwrap();
        let HostEvent::Tile(revision, Some(_)) = receive_host(host, &message) else {
            panic!("expected a tile view");
        };
        let activate = host.tile_activate(revision, u16::MAX, 0, UNTIL).unwrap().unwrap();
        let PluginEvent::TileActivate {
            id: request,
            current: true,
            ..
        } = receive_plugin(plugin, id, &activate)
        else {
            panic!("expected a tile activation");
        };
        let reply = plugin.reply(0, request, true).unwrap();
        assert!(matches!(receive_host(host, &reply), HostEvent::Replied(_)));

        let notice = plugin
            .notify(
                Text::new(&"t".repeat(MAX_TITLE)).unwrap(),
                Text::new(&"n".repeat(MAX_NOTICE)).unwrap(),
                Some(u16::MAX),
            )
            .unwrap();
        assert!(matches!(receive_host(host, &notice), HostEvent::Notify { .. }));
    }

    fn launcher_routes(host: &mut Host, plugin: &mut Plugin, id: PluginId) {
        let query = host
            .query(Number::MAX, Text::new(&"q".repeat(MAX_QUERY)).unwrap())
            .unwrap()
            .unwrap();
        assert!(matches!(receive_plugin(plugin, id, &query), PluginEvent::Query { .. }));
        let mut items = LauncherItems::default();
        for _ in 0..MAX_LAUNCHER_ITEMS {
            items.push(widest_launcher_item()).unwrap();
        }
        // The supervisor handles Results before dispatching to Host::received.
        let results = round_trip(&Message::V01(Route::Results {
            id: Number::MAX,
            done: true,
            items,
        }));
        assert!(matches!(results, Message::V01(Route::Results { id, .. }) if host.launcher() == Some(id)));

        let open = host.open_result(Number::MAX, u16::MAX, 0, UNTIL).unwrap().unwrap();
        let PluginEvent::OpenResult { id: request, .. } = receive_plugin(plugin, id, &open) else {
            panic!("expected an open result");
        };
        let reply = plugin.reply(0, request, true).unwrap();
        assert!(matches!(receive_host(host, &reply), HostEvent::Replied(_)));
    }
}

#[test]
#[ignore = "release codec timing sample"]
fn wire_cost() {
    use std::hint::black_box;
    use std::time::Instant;

    const RUNS: usize = 200_000;
    let mut buttons = Buttons::default();
    buttons
        .push(Button {
            icon: Icon::App(Text::new("Spotify.exe").unwrap()),
            action: Some(Action::OpenNow),
            scroll: None,
            badge: None,
            graph: None,
        })
        .unwrap();
    buttons
        .push(Button {
            icon: Icon::Pause,
            action: Some(Action::Plugin(2)),
            scroll: Some(7),
            badge: None,
            graph: None,
        })
        .unwrap();
    let mut menu = Menu::default();
    for (label, action) in [
        ("Previous track", Action::Plugin(3)),
        ("Next track", Action::Plugin(4)),
        ("Open Now", Action::OpenNow),
    ] {
        menu.push(MenuItem::new(Text::new(label).unwrap(), action)).unwrap();
    }
    let view = DockView::new(
        Text::new("Everything in Its Right Place - Radiohead").unwrap(),
        buttons,
        menu,
    )
    .unwrap();
    let message = Message::V01(Route::DockView {
        section: Section::FIRST,
        revision: Number::MIN,
        view: Some(view),
    });
    let mut frame = [0; HEADER + MAX_FRAME];
    let len = encode(&message, &mut frame).unwrap();
    let started = Instant::now();
    for _ in 0..RUNS {
        black_box(encode(black_box(&message), black_box(&mut frame)).unwrap());
    }
    let encode_ns = started.elapsed().as_nanos() / RUNS as u128;
    let started = Instant::now();
    for _ in 0..RUNS {
        black_box(decode(black_box(&frame[..len])).unwrap());
    }
    let decode_ns = started.elapsed().as_nanos() / RUNS as u128;
    eprintln!("Media view: {len} bytes including header, encode {encode_ns} ns, decode {decode_ns} ns");
}

// Companions push `MenuItem::default()` as their Open Now entry.
#[test]
fn the_default_menu_item_opens_now() {
    let item = MenuItem::default();
    assert!(matches!(&item, MenuItem::Item { label, .. } if label.as_str() == "Open Now"));
    assert_eq!(item.action(), Some(Action::OpenNow));
}

#[test]
fn card_parts_come_before_the_buttons() {
    let mut buttons = Buttons::default();
    buttons
        .push(Button {
            icon: Icon::Pause,
            action: Some(Action::Plugin(2)),
            scroll: Some(7),
            badge: None,
            graph: None,
        })
        .unwrap();
    let mut view = DockView::new(Text::new("Track").unwrap(), buttons, Menu::default()).unwrap();
    assert_eq!((view.parts(), view.action_at(0)), (1, Some(Action::Plugin(2))));
    view.card = Some(Card {
        title: Text::new("Track").unwrap(),
        subtitle: None,
        app: None,
        art: None,
        icon: None,
        action: Some(Action::OpenNow),
        scroll: Some(8),
        swipe: None,
        graph: None,
        layout: CardLayout::Full,
        indicator: false,
    });
    assert_eq!(view.parts(), 2);
    assert_eq!(view.action_at(0), Some(Action::OpenNow));
    assert_eq!(view.action_at(1), Some(Action::Plugin(2)));
    assert_eq!(view.action_at(2), None);
    assert_eq!(view.scroll_at(0), Some(8));
    assert_eq!(view.scroll_at(1), Some(7));
    assert_eq!(view.scroll_at(2), None);
    assert!(Art::new(MAX_ART_SIDE + 1, &[]).is_err());
    assert!(Art::new(2, &[0; 11]).is_err());
}

#[test]
fn settings_route_is_bounded_and_leaves_existing_tags_unchanged() {
    let mut settings = Settings::default();
    for i in 0..MAX_SETTINGS {
        let key = format!("{i:032}");
        settings
            .push(&key, SettingValue::text(&"x".repeat(MAX_SETTING_TEXT)).unwrap())
            .unwrap();
    }
    let message = Message::V01(Route::Settings(settings));
    let mut frame = [0; HEADER + MAX_FRAME];
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(frame[HEADER..HEADER + 3], [1, 6, 12]);
    assert_eq!(
        len,
        HEADER + 3 + MAX_SETTINGS * (2 + MAX_SETTING_KEY + 1 + 2 + MAX_SETTING_TEXT)
    );
    assert_eq!(decode(&frame[..len]), Ok(message));
    frame[HEADER + 2] += 1;
    assert_eq!(decode(&frame[..len]), Err(Error::Count));
    frame[HEADER + 2] -= 1;
    let entry = 2 + MAX_SETTING_KEY + 1 + 2 + MAX_SETTING_TEXT;
    let first_key = HEADER + 3 + 2;
    frame.copy_within(first_key..first_key + MAX_SETTING_KEY, first_key + entry);
    assert_eq!(decode(&frame[..len]), Err(Error::Text));

    let reply = Message::V01(Route::Activated {
        section: Section::FIRST,
        id: Number::MIN,
        accepted: true,
    });
    let len = encode(&reply, &mut frame).unwrap();
    assert_eq!(&frame[..len], &[12, 0, 0, 0, 1, 5, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1]);
}

#[test]
fn companion_accepts_settings_after_initialize_without_changing_its_state() {
    use wisp_plugin_api::lifecycle::{Plugin, PluginEvent};
    let mut plugin = Plugin::connected(10);
    let mut settings = Settings::default();
    settings.push("text", SettingValue::text("").unwrap()).unwrap();
    let message = Message::V01(Route::Settings(settings.clone()));
    assert!(matches!(
        plugin.received(1, 10, "test@wisp", message.clone()),
        Err(Error::State)
    ));
    let id = Number::MIN;
    plugin
        .received(
            1,
            10,
            "test@wisp",
            Message::V01(Route::Initialize {
                id,
                plugin: PluginId::parse("test@wisp").unwrap(),
            }),
        )
        .unwrap();
    plugin.reply(2, id, true).unwrap();
    assert!(
        matches!(plugin.received(3, 10, "test@wisp", message), Ok(PluginEvent::Settings(actual)) if actual == settings)
    );
    assert!(plugin.view(None).is_ok());
}

#[test]
fn hover_cards_and_badges_are_bounded() {
    let mut frame = [0; HEADER + MAX_FRAME];
    let mut buttons = Buttons::default();
    buttons
        .push(Button {
            icon: Icon::Label(Text::new("4:58").unwrap()),
            action: None,
            scroll: Some(1),
            badge: Some(Badge::Count(150)),
            graph: None,
        })
        .unwrap();
    let mut view = DockView::new(Text::new("Focus Timer").unwrap(), buttons, Menu::default()).unwrap();
    let mut hover = HoverCard::new(Text::new("Ends at 16:36").unwrap());
    hover
        .push(HoverRow::Text {
            label: Text::new("Total").unwrap(),
            value: Text::new("25:00").unwrap(),
        })
        .unwrap();
    hover
        .push(HoverRow::IconText {
            icon: Icon::Timer,
            text: Text::new("Running").unwrap(),
        })
        .unwrap();
    hover
        .push(HoverRow::Progress {
            label: Text::new("Time left").unwrap(),
            fraction: 500,
        })
        .unwrap();
    view.hover = Some(hover);
    view.badge = Some(Badge::Dot);
    let message = Message::V01(Route::DockView {
        section: Section::FIRST,
        revision: Number::MIN,
        view: Some(view),
    });
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(decode(&frame[..len]), Ok(message));

    // The section badge follows the hover card, so the last progress value ends two bytes before it.
    frame[len - 3..len - 1].copy_from_slice(&(PROGRESS_STEPS + 1).to_le_bytes());
    assert_eq!(decode(&frame[..len]), Err(Error::Number));

    let mut full = HoverCard::new(Text::new("Title").unwrap());
    for _ in 0..MAX_HOVER_ROWS {
        full.push(HoverRow::Progress {
            label: Text::new("Left").unwrap(),
            fraction: 1,
        })
        .unwrap();
    }
    assert!(
        full.push(HoverRow::Progress {
            label: Text::new("Left").unwrap(),
            fraction: 1,
        })
        .is_err()
    );
    assert!(
        HoverCard::new(Text::new("Title").unwrap())
            .push(HoverRow::Progress {
                label: Text::new("Left").unwrap(),
                fraction: PROGRESS_STEPS + 1,
            })
            .is_err()
    );
}

#[test]
fn line_and_timeline_rows_round_trip_and_reject_invalid_times() {
    let mut hover = HoverCard::new(Text::new("Midnight City").unwrap());
    hover
        .push(HoverRow::Line {
            text: Text::new("M83").unwrap(),
        })
        .unwrap();
    hover
        .push(HoverRow::Timeline {
            position_ms: 83_400,
            duration_ms: 225_000,
            playing: true,
        })
        .unwrap();
    hover
        .push(HoverRow::Timeline {
            position_ms: 5,
            duration_ms: 5,
            playing: false,
        })
        .unwrap();
    let mut buttons = Buttons::default();
    buttons
        .push(Button {
            icon: Icon::Music,
            action: None,
            scroll: None,
            badge: None,
            graph: None,
        })
        .unwrap();
    let mut view = DockView::new(Text::new("Playing").unwrap(), buttons, Menu::default()).unwrap();
    view.hover = Some(hover);
    let message = Message::V01(Route::DockView {
        section: Section::FIRST,
        revision: Number::MIN,
        view: Some(view),
    });
    let mut frame = [0; HEADER + MAX_FRAME];
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(decode(&frame[..len]), Ok(message));

    for (position_ms, duration_ms) in [(0, 0), (1, 0), (10, 9), (u32::MAX, u32::MAX - 1)] {
        assert!(
            HoverCard::new(Text::new("Title").unwrap())
                .push(HoverRow::Timeline {
                    position_ms,
                    duration_ms,
                    playing: false,
                })
                .is_err()
        );
    }
}

#[test]
fn scroll_and_attention_have_bounded_routes() {
    let mut frame = [0; HEADER + MAX_FRAME];
    for steps in [i16::MIN, -1, 1, i16::MAX] {
        let message = Message::V01(Route::Scroll {
            section: Section::FIRST,
            id: Number::MIN,
            revision: Number::MAX,
            action: 0x1234,
            notches: NonZeroI16::new(steps).unwrap(),
        });
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(len, 27);
        assert_eq!(frame[HEADER..HEADER + 2], [1, 7]);
        assert_eq!(frame[len - 2..len], steps.to_le_bytes());
        assert_eq!(decode(&frame[..len]), Ok(message));
        frame[HEADER] = 2;
        assert_eq!(decode(&frame[..len]), Err(Error::Version));
        frame[HEADER] = 1;
        frame[len - 2..len].fill(0);
        assert_eq!(decode(&frame[..len]), Err(Error::Number));
    }
    for active in [true, false] {
        let message = Message::V01(Route::Attention {
            section: Section::FIRST,
            active,
        });
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(&frame[..len], &[4, 0, 0, 0, 1, 8, 0, u8::from(active)]);
        assert_eq!(decode(&frame[..len]), Ok(message));
        frame[HEADER] = 2;
        assert_eq!(decode(&frame[..len]), Err(Error::Version));
        frame[HEADER] = 1;
        frame[len - 1] = 2;
        assert_eq!(decode(&frame[..len]), Err(Error::Tag));
    }
}

#[test]
fn richer_setting_kinds_and_shortcuts_have_bounded_routes() {
    let values = [
        (2, SettingValue::text("plain").unwrap()),
        (3, SettingValue::color("#112233").unwrap()),
        (4, SettingValue::path(r"C:\Users\me\file.txt").unwrap()),
        (5, SettingValue::secret("hunter2").unwrap()),
    ];
    let mut frame = [0; HEADER + MAX_FRAME];
    for (tag, value) in values {
        let mut settings = Settings::default();
        settings.push("k", value).unwrap();
        let message = Message::V01(Route::Settings(settings));
        let len = encode(&message, &mut frame).unwrap();
        // Version, route, count, key length, key, value tag.
        assert_eq!(frame[HEADER + 6], tag);
        assert_eq!(decode(&frame[..len]), Ok(message));
        frame[HEADER + 6] = 6;
        assert_eq!(decode(&frame[..len]), Err(Error::Tag));
        frame[HEADER + 6] = tag;
        frame[HEADER + 7..HEADER + 9].copy_from_slice(&((MAX_SETTING_TEXT + 1) as u16).to_le_bytes());
        assert_eq!(decode(&frame[..len]), Err(Error::Text));
    }

    for (tag, route, len_with_header) in [
        (
            11,
            Route::Shortcut {
                id: Number::MIN,
                shortcut: 7,
            },
            HEADER + 11,
        ),
        (12, Route::ShortcutDone { id: Number::MAX }, HEADER + 10),
    ] {
        let message = Message::V01(route);
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(len, len_with_header);
        assert_eq!(frame[HEADER + 1], tag);
        assert_eq!(decode(&frame[..len]), Ok(message));
        frame[HEADER + 2..HEADER + 10].fill(0);
        assert_eq!(decode(&frame[..len]), Err(Error::Number));
        frame[HEADER + 1] = u8::MAX;
        assert_eq!(decode(&frame[..len]), Err(Error::UnknownRoute(u8::MAX)));
    }
}

#[test]
fn shortcut_uses_the_pending_request() {
    use wisp_plugin_api::lifecycle::{Disposition, Host, HostEvent, Plugin, PluginEvent};
    let mut host = Host::starting(7, 10, true);
    let mut plugin = Plugin::connected(10);
    let init = host.connected(0, PluginId::parse("test@wisp").unwrap()).unwrap();
    let PluginEvent::Initialize(id) = plugin.received(1, 10, "test@wisp", init).unwrap() else {
        panic!("expected initialize");
    };
    let reply = plugin.reply(1, id, true).unwrap();
    assert!(matches!(host.received(7, 2, reply), Ok(HostEvent::Initialized)));
    let HostEvent::View(revision, _) = host.received(7, 3, plugin.view(None).unwrap()).unwrap() else {
        panic!("expected view");
    };
    let press = host.shortcut(3, 4, 10).unwrap().unwrap();
    assert!(matches!(host.shortcut(3, 4, 10), Ok(None)));
    assert!(host.activate(revision, 1, 4, 10).unwrap().is_none());
    let PluginEvent::Shortcut { id, shortcut } = plugin.received(5, 10, "test@wisp", press).unwrap() else {
        panic!("expected shortcut");
    };
    assert_eq!(shortcut, 3);
    let reply = plugin.shortcut_reply(6, id).unwrap();
    assert!(matches!(
        host.received(7, 7, reply),
        Ok(HostEvent::Replied(Disposition::Replied(actual))) if actual == id
    ));
    assert!(plugin.shortcut_reply(8, id).is_err());
    assert!(matches!(
        host.shortcut(3, 9, 10),
        Ok(Some(Message::V01(Route::Shortcut { shortcut: 3, .. })))
    ));
}

#[test]
fn tiles_and_notices_have_bounded_routes() {
    let mut frame = [0; HEADER + MAX_FRAME];
    let message = Message::V01(Route::TileView {
        tile: TileIndex::FIRST,
        revision: Number::MIN,
        view: None,
    });
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(len, HEADER + 12);
    assert_eq!(frame[HEADER..HEADER + 2], [1, 13]);
    assert_eq!(decode(&frame[..len]), Ok(message));
    frame[HEADER + 2] = MAX_TILES as u8;
    assert_eq!(decode(&frame[..len]), Err(Error::Count));
    frame[HEADER + 2] = 0;

    let tile = Tile {
        icon: None,
        label: Text::new("A").unwrap(),
        state: TileState::Off,
        action: None,
        enabled: true,
    };
    let message = Message::V01(Route::TileView {
        tile: TileIndex::FIRST,
        revision: Number::MIN,
        view: Some(tile),
    });
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(decode(&frame[..len]), Ok(message));
    let state = HEADER + 1 + 1 + 1 + 8 + 1 + 1 + 2 + 1;
    assert_eq!(frame[state], 0);
    frame[state] = 3;
    assert_eq!(decode(&frame[..len]), Err(Error::Tag));
    frame[state] = 0;
    frame[len - 1] = 2;
    assert_eq!(decode(&frame[..len]), Err(Error::Tag));

    let message = Message::V01(Route::Notify {
        title: Text::new("Timer").unwrap(),
        body: Text::new("Time is up").unwrap(),
        action: Some(2),
    });
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(frame[HEADER..HEADER + 2], [1, 16]);
    assert_eq!(decode(&frame[..len]), Ok(message));
    frame[len - 3] = 2;
    assert_eq!(decode(&frame[..len]), Err(Error::Tag));

    let activate = Message::V01(Route::TileActivate {
        tile: TileIndex::FIRST,
        id: Number::MIN,
        revision: Number::MIN,
        action: 9,
    });
    let len = encode(&activate, &mut frame).unwrap();
    assert_eq!(len, HEADER + 21);
    assert_eq!(decode(&frame[..len]), Ok(activate));
    let activated = Message::V01(Route::TileActivated {
        tile: TileIndex::FIRST,
        id: Number::MIN,
        accepted: true,
    });
    let len = encode(&activated, &mut frame).unwrap();
    assert_eq!(len, HEADER + 12);
    assert_eq!(decode(&frame[..len]), Ok(activated));
}

#[test]
fn scroll_uses_the_pending_request_and_attention_is_independent() {
    use wisp_plugin_api::lifecycle::{Disposition, Host, HostEvent, Plugin, PluginEvent};
    let mut host = Host::starting(7, 10, true);
    let mut plugin = Plugin::connected(10);
    let init = host.connected(0, PluginId::parse("test@wisp").unwrap()).unwrap();
    let PluginEvent::Initialize(id) = plugin.received(1, 10, "test@wisp", init).unwrap() else {
        panic!("expected initialize");
    };
    let reply = plugin.reply(1, id, true).unwrap();
    assert!(matches!(host.received(7, 2, reply), Ok(HostEvent::Initialized)));
    let attention = Message::V01(Route::Attention {
        section: Section::FIRST,
        active: true,
    });
    assert!(matches!(host.received(7, 2, attention.clone()), Err(Error::State)));
    let HostEvent::View(revision, _) = host.received(7, 3, plugin.view(None).unwrap()).unwrap() else {
        panic!("expected view");
    };
    let notches = NonZeroI16::new(-5).unwrap();
    let scroll = host.scroll(revision, 9, notches, 4, 10).unwrap().unwrap();
    let PluginEvent::Scroll {
        section: Section::FIRST,
        id,
        action: 9,
        notches: actual,
        current: true,
    } = plugin.received(5, 10, "test@wisp", scroll).unwrap()
    else {
        panic!("expected scroll");
    };
    assert_eq!(actual, notches);
    assert!(host.activate(revision, 1, 5, 10).unwrap().is_none());
    assert!(matches!(host.received(6, 5, attention.clone()), Err(Error::Stale)));
    assert!(matches!(
        host.received(7, 5, attention),
        Ok(HostEvent::Attention(Section::FIRST, true))
    ));
    assert!(matches!(
        host.received(7, 6, plugin.reply(6, id, true).unwrap()),
        Ok(HostEvent::Replied(Disposition::Replied(actual))) if actual == id
    ));
    assert!(matches!(
        host.received(7, 7, plugin.attention(false).unwrap().unwrap()),
        Ok(HostEvent::Attention(Section::FIRST, false))
    ));
    assert!(host.close(7).is_none());
}

#[test]
fn tile_activation_uses_the_pending_request() {
    use wisp_plugin_api::lifecycle::{Disposition, Host, HostEvent, Plugin, PluginEvent};
    let mut host = Host::starting(7, 10, true);
    let mut plugin = Plugin::connected(10);
    let init = host.connected(0, PluginId::parse("test@wisp").unwrap()).unwrap();
    let PluginEvent::Initialize(id) = plugin.received(1, 10, "test@wisp", init).unwrap() else {
        panic!("expected initialize");
    };
    let reply = plugin.reply(1, id, true).unwrap();
    assert!(matches!(host.received(7, 2, reply), Ok(HostEvent::Initialized)));
    let tile = Tile {
        icon: Some(Icon::Timer),
        label: Text::new("Timer").unwrap(),
        state: TileState::On,
        action: Some(4),
        enabled: true,
    };
    let view = plugin.tile_view(TileIndex::FIRST, Some(tile.clone())).unwrap();
    let HostEvent::Tile(revision, Some(shown)) = host.received(7, 3, view).unwrap() else {
        panic!("expected tile view");
    };
    assert_eq!((shown, revision.tile), (tile, TileIndex::FIRST));
    let click = host.tile_activate(revision, 4, 4, 10).unwrap().unwrap();
    let PluginEvent::TileActivate {
        tile,
        id,
        action,
        current,
    } = plugin.received(5, 10, "test@wisp", click).unwrap()
    else {
        panic!("expected tile activate");
    };
    assert_eq!((tile, action, current), (TileIndex::FIRST, 4, true));
    let reply = plugin.reply(6, id, true).unwrap();
    assert!(matches!(
        host.received(7, 7, reply),
        Ok(HostEvent::Replied(Disposition::Replied(actual))) if actual == id
    ));
}

#[test]
fn icons_and_environment_have_bounded_fields() {
    let mut frame = [0; HEADER + MAX_FRAME];
    let rgba = [107; MAX_ICON_SIDE * MAX_ICON_SIDE * 4];
    let image = IconImage::new(MAX_ICON_SIDE, IconFormat::Rgba, &rgba).unwrap();
    let message = Message::V01(Route::RegisterIcon { id: u16::MAX, image });
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(len, HEADER + 6 + rgba.len());
    assert_eq!(decode(&frame[..len]), Ok(message));
    frame[HEADER + 6] += 1;
    assert_eq!(decode(&frame[..len]), Err(Error::Number));
    frame[HEADER + 5] += 1;
    assert_eq!(decode(&frame[..len]), Err(Error::Count));

    let message = Message::V01(Route::Environment(Environment {
        dark: false,
        accent: [19, 63, 89],
        edge: Edge::Right,
        dpi: NonZeroU16::new(144).unwrap(),
        language: Text::new("sr-Latn-RS").unwrap(),
        reduced_motion: true,
    }));
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(decode(&frame[..len]), Ok(message));
    frame[HEADER + 6] = 3;
    assert_eq!(decode(&frame[..len]), Err(Error::Tag));
}

#[test]
fn only_query_text_allows_empty() {
    let text = QueryText::new("").unwrap();
    assert_eq!(Text::<MAX_APP_ID>::new(""), Err(Error::Text));
    assert_eq!(QueryText::new("\n"), Err(Error::Text));
    assert_eq!(QueryText::new(&"q".repeat(MAX_QUERY + 1)), Err(Error::Text));
    let query = Message::V01(Route::Query { id: Number::MIN, text });
    let mut frame = [0; HEADER + MAX_FRAME];
    let len = encode(&query, &mut frame).unwrap();
    assert_eq!(len, HEADER + 12);
    assert_eq!(&frame[len - 2..len], &[0, 0]);
    assert_eq!(decode(&frame[..len]), Ok(query));
}

#[test]
fn launcher_routes_are_bounded_and_open_reuses_the_query_id() {
    use wisp_plugin_api::lifecycle::{Plugin, PluginEvent};
    let mut frame = [0; HEADER + MAX_FRAME];
    let text = Text::new(&"q".repeat(MAX_QUERY)).unwrap();
    let message = Message::V01(Route::Query { id: Number::MIN, text });
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(len, HEADER + 2 + 8 + 2 + MAX_QUERY);
    assert_eq!(decode(&frame[..len]), Ok(message));

    let mut items = LauncherItems::default();
    for _ in 0..MAX_LAUNCHER_ITEMS {
        items.push(widest_launcher_item()).unwrap();
    }
    let results = Message::V01(Route::Results {
        id: Number::MAX,
        done: true,
        items,
    });
    let len = encode(&results, &mut frame).unwrap();
    assert_eq!(decode(&frame[..len]), Ok(results));
    frame[HEADER + 2 + 8 + 1] = (MAX_LAUNCHER_ITEMS + 1) as u8;
    assert_eq!(decode(&frame[..len]), Err(Error::Count));

    let mut plugin = Plugin::connected(10);
    let id = Number::MIN;
    plugin
        .received(
            1,
            10,
            "test@wisp",
            Message::V01(Route::Initialize {
                id,
                plugin: PluginId::parse("test@wisp").unwrap(),
            }),
        )
        .unwrap();
    plugin.reply(2, id, true).unwrap();
    let query = wisp_plugin_api::Number::new(7).unwrap();
    assert!(matches!(
        plugin.received(
            3,
            10,
            "test@wisp",
            Message::V01(Route::Query {
                id: query,
                text: Text::new("cb notes").unwrap(),
            }),
        ),
        Ok(PluginEvent::Query { id, .. }) if id == query
    ));
    assert!(matches!(
        plugin.received(
            4,
            10,
            "test@wisp",
            Message::V01(Route::Query {
                id: query,
                text: Text::new("cb again").unwrap(),
            }),
        ),
        Err(Error::State)
    ));
    assert!(matches!(
        plugin.received(
            5,
            10,
            "test@wisp",
            Message::V01(Route::OpenResult {
                id: query,
                action: 3,
            }),
        ),
        Ok(PluginEvent::OpenResult { id, action }) if id == query && action == 3
    ));
    let reply = plugin.reply(6, query, true).unwrap();
    assert!(
        matches!(reply, Message::V01(Route::Activated { section: Section::FIRST, id, accepted: true }) if id == query)
    );
}

#[test]
fn checked_and_disabled_menu_items_have_independent_activation() {
    let mut buttons = Buttons::default();
    buttons.push(Button::default()).unwrap();
    let mut menu = Menu::default();
    menu.push(MenuItem::Separator).unwrap();
    for (action, disabled) in [(Action::Plugin(1), true), (Action::Plugin(2), false)] {
        menu.push(MenuItem::Item {
            label: Text::new("Repeat").unwrap(),
            icon: Some(Icon::CustomAccent(1)),
            action,
            checked: true,
            disabled,
        })
        .unwrap();
    }
    let view = DockView::new(Text::new("Playback").unwrap(), buttons, menu).unwrap();
    assert!(!view.has_action(Action::Plugin(1)));
    assert!(view.has_action(Action::Plugin(2)));
}

#[test]
fn a_card_offers_its_swipe_actions() {
    let card = Card {
        title: Text::new("Note").unwrap(),
        subtitle: None,
        app: None,
        art: None,
        icon: None,
        action: None,
        scroll: None,
        swipe: Some(Swipe {
            previous: None,
            next: Some(6),
            kind: SwipeKind::Items,
        }),
        graph: None,
        layout: CardLayout::Full,
        indicator: false,
    };
    let view = DockView::card_only(Text::new("Notes").unwrap(), card, Menu::default());
    assert!(view.has_action(Action::Plugin(6)));
    assert!(!view.has_action(Action::Plugin(5)));
}

#[test]
fn clock_wire_validates_progress_and_notches() {
    let mut frame = [0; 32];
    let view = |progress| {
        Message::V01(Route::ClockView {
            revision: Number::MIN,
            face: Some(ClockFace {
                progress: Some(progress),
                ..ClockFace::default()
            }),
        })
    };
    assert_eq!(encode(&view(PROGRESS_STEPS + 1), &mut frame), Err(Error::Number));
    let len = encode(&view(PROGRESS_STEPS), &mut frame).unwrap();
    assert_eq!(frame[HEADER + 1], 20);
    frame[len - 3..len - 1].copy_from_slice(&(PROGRESS_STEPS + 1).to_le_bytes());
    assert_eq!(decode(&frame[..len]), Err(Error::Number));

    let len = encode(
        &Message::V01(Route::ClockActivate {
            id: Number::MIN,
            input: ClockInput::Scroll(NonZeroI16::MIN),
        }),
        &mut frame,
    )
    .unwrap();
    assert_eq!(frame[HEADER + 1], 21);
    frame[len - 2..len].fill(0);
    assert_eq!(decode(&frame[..len]), Err(Error::Number));

    let len = encode(
        &Message::V01(Route::ClockActivated {
            id: Number::MIN,
            accepted: true,
        }),
        &mut frame,
    )
    .unwrap();
    assert_eq!(frame[HEADER + 1], 22);
    frame[len - 1] = 2;
    assert_eq!(decode(&frame[..len]), Err(Error::Tag));
}

#[test]
fn card_only_view_round_trips() {
    let view = DockView::card_only(
        Text::new("Status").unwrap(),
        Card {
            title: Text::new("Ready").unwrap(),
            subtitle: None,
            app: None,
            art: None,
            icon: Some(Icon::Note),
            action: Some(Action::Plugin(3)),
            scroll: Some(4),
            swipe: None,
            graph: None,
            layout: CardLayout::Full,
            indicator: false,
        },
        Menu::default(),
    );
    assert_eq!(view.parts(), 1);
    assert!(view.buttons().is_empty());
    assert_eq!(view.action_at(0), Some(Action::Plugin(3)));
    assert_eq!(view.scroll_at(0), Some(4));
    assert_eq!(view.action_at(1), None);
    let mut message = Message::V01(Route::DockView {
        section: Section::FIRST,
        revision: Number::MIN,
        view: Some(view),
    });
    let mut frame = [0; HEADER + MAX_FRAME];
    let len = encode(&message, &mut frame).unwrap();
    assert_eq!(decode(&frame[..len]), Ok(message.clone()));
    if let Message::V01(Route::DockView { view: Some(view), .. }) = &mut message {
        view.card = None;
    }
    assert_eq!(encode(&message, &mut frame), Err(Error::Count));
}

#[test]
fn compact_card_layout_and_indicator_round_trip() {
    let view = DockView::card_only(
        Text::new("Track").unwrap(),
        Card {
            title: Text::new("Song").unwrap(),
            subtitle: None,
            app: None,
            art: None,
            icon: Some(Icon::Music),
            action: Some(Action::Plugin(1)),
            scroll: Some(5),
            swipe: Some(Swipe {
                previous: Some(7),
                next: None,
                kind: SwipeKind::Items,
            }),
            graph: None,
            layout: CardLayout::Compact,
            indicator: true,
        },
        Menu::default(),
    );
    let message = Message::V01(Route::DockView {
        section: Section::FIRST,
        revision: Number::MIN,
        view: Some(view),
    });
    let mut frame = [0; HEADER + MAX_FRAME];
    let len = encode(&message, &mut frame).unwrap();
    // The swipe flag, its kind and actions, then the graph flag, the layout
    // and indicator, then the buttons count, menu count and hover flag.
    assert_eq!(&frame[len - 6..len - 4], &[1, 1]);
    assert_eq!(&frame[len - 13..len - 7], &[1, 1, 1, 7, 0, 0]);
    let layout = len - 6;
    assert_eq!(decode(&frame[..len]), Ok(message));
    // An unknown layout tag is rejected.
    frame[layout] = 2;
    assert_eq!(decode(&frame[..len]), Err(Error::Tag));
    // The indicator flag is a boolean.
    frame[layout] = 0;
    frame[layout + 1] = 2;
    assert_eq!(decode(&frame[..len]), Err(Error::Tag));
    frame[layout + 1] = 0;
    let Message::V01(Route::DockView { view: Some(view), .. }) = decode(&frame[..len]).unwrap() else {
        unreachable!()
    };
    let card = view.card.unwrap();
    assert_eq!((card.layout, card.indicator), (CardLayout::Full, false));
    assert_eq!(
        card.swipe,
        Some(Swipe {
            previous: Some(7),
            next: None,
            kind: SwipeKind::Items,
        })
    );
}

#[test]
fn attention_requested_early_follows_the_first_section_view() {
    use wisp_plugin_api::lifecycle::{Host, HostEvent, Plugin};
    let id = PluginId::parse("test@wisp").unwrap();
    let mut host = Host::starting(1, 100, true);
    let mut plugin = Plugin::connected(100);
    assert_eq!(plugin.attention(false), Ok(None));
    let initialize = host.connected(0, id).unwrap();
    plugin.received(0, 100, id.as_str(), initialize).unwrap();
    host.received(1, 0, plugin.reply(0, Number::MIN, true).unwrap())
        .unwrap();
    assert_eq!(plugin.attention(true), Ok(None));
    assert!(plugin.take_attention(Section::FIRST).is_none());
    host.received(1, 0, plugin.view(None).unwrap()).unwrap();
    let attention = plugin.take_attention(Section::FIRST).unwrap();
    assert!(matches!(
        host.received(1, 0, attention),
        Ok(HostEvent::Attention(Section::FIRST, true))
    ));
    assert!(plugin.take_attention(Section::FIRST).is_none());
}

#[test]
fn a_launcher_only_host_reaches_ready_without_a_first_view() {
    use wisp_plugin_api::lifecycle::{Host, HostEvent, Plugin, PluginEvent};
    let id = PluginId::parse("clip@wisp").unwrap();
    let query = Number::new(9).unwrap();
    let text = QueryText::new("milk").unwrap();
    for expects_view in [true, false] {
        let mut host = Host::starting(1, 100, expects_view);
        let mut plugin = Plugin::connected(100);
        let initialize = host.connected(0, id).unwrap();
        let PluginEvent::Initialize(number) = plugin.received(0, 100, id.as_str(), initialize).unwrap() else {
            panic!("expected initialize");
        };
        assert!(matches!(
            host.received(1, 0, plugin.reply(0, number, true).unwrap()),
            Ok(HostEvent::Initialized)
        ));
        let sent = if expects_view {
            // A visual contribution keeps the first-view deadline.
            assert!(!host.ready());
            assert!(host.query(query, text.clone()).unwrap().is_none());
            host.received(1, 0, plugin.view(None).unwrap()).unwrap();
            assert!(host.ready());
            host.query(query, text.clone()).unwrap()
        } else {
            // No visual contribution: the handshake alone makes it ready.
            assert!(host.ready());
            host.query(query, text.clone()).unwrap()
        };
        assert!(matches!(sent, Some(Message::V01(Route::Query { id, .. })) if id == query));
    }
}

use core::num::NonZeroI16;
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
    prop_oneof![Just(Action::OpenNow), any::<u16>().prop_map(Action::Plugin)]
}

fn art() -> impl Strategy<Value = Art> {
    (1..=6_usize).prop_flat_map(|side| {
        proptest::collection::vec(any::<u8>(), side * side * 3).prop_map(move |rgb| Art::new(side, &rgb).unwrap())
    })
}

fn card() -> impl Strategy<Value = Card> {
    (
        text(),
        proptest::option::of(text()),
        proptest::option::of(text()),
        proptest::option::of(art()),
        proptest::option::of(action()),
    )
        .prop_map(|(title, subtitle, app, art, action)| Card {
            title,
            subtitle,
            app,
            art,
            action,
        })
}

fn view() -> impl Strategy<Value = DockView> {
    let icon = prop_oneof![
        Just(Icon::Music),
        Just(Icon::Play),
        Just(Icon::Pause),
        Just(Icon::Previous),
        Just(Icon::Next),
        text().prop_map(Icon::App)
    ];
    let button = (icon, proptest::option::of(action())).prop_map(|(icon, action)| Button { icon, action });
    let item = (text(), action()).prop_map(|(label, action)| MenuItem { label, action });
    (
        text(),
        proptest::option::of(card()),
        proptest::collection::vec(button, 1..=MAX_BUTTONS),
        proptest::collection::vec(item, 0..=MAX_MENU),
    )
        .prop_map(|(tooltip, card, buttons, menu)| {
            let mut buttons_list = Buttons::default();
            let mut menu_list = Menu::default();
            for button in buttons {
                buttons_list.push(button).unwrap();
            }
            for item in menu {
                menu_list.push(item).unwrap();
            }
            let mut view = DockView::new(tooltip, buttons_list, menu_list).unwrap();
            view.card = card;
            view
        })
}

fn settings() -> impl Strategy<Value = Settings> {
    let value = prop_oneof![
        any::<bool>().prop_map(SettingValue::Toggle),
        any::<i64>().prop_map(SettingValue::Number),
        proptest::collection::vec(0x20..=0x7e_u8, 0..=MAX_SETTING_TEXT)
            .prop_map(|bytes| SettingValue::text(core::str::from_utf8(&bytes).unwrap()).unwrap()),
    ];
    proptest::collection::btree_map("[a-z0-9-]{1,32}", value, 0..=MAX_SETTINGS).prop_map(|values| {
        let mut settings = Settings::default();
        for (key, value) in values {
            settings.push(&key, value).unwrap();
        }
        settings
    })
}

fn route() -> impl Strategy<Value = Route> {
    prop_oneof![
        settings().prop_map(Route::Settings),
        (number(), "[a-z][a-z0-9]{0,12}@[a-z][a-z0-9]{0,12}").prop_map(|(id, plugin)| Route::Initialize {
            id,
            plugin: PluginId::parse(&plugin).unwrap()
        }),
        number().prop_map(|id| Route::Initialized { id }),
        (number(), proptest::option::of(view())).prop_map(|(revision, view)| Route::DockView { revision, view }),
        (number(), number(), any::<u16>()).prop_map(|(id, revision, action)| Route::Activate { id, revision, action }),
        (number(), any::<bool>()).prop_map(|(id, accepted)| Route::Activated { id, accepted }),
    ]
}

proptest! {
    #[test]
    fn versioned_messages_round_trip(route in route()) {
        for version in [Version::V01, Version::V02] {
            let message = version.message(route.clone());
            let mut bytes = [0; HEADER + MAX_FRAME];
            let len = encode(&message, &mut bytes).unwrap();
            prop_assert_eq!(&decode(&bytes[..len]).unwrap(), &message);
            prop_assert!(decode(&bytes[..len - 1]).is_err());
            prop_assert!(encode(&message, &mut bytes[..len - 1]).is_err());
        }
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

#[test]
fn exact_frame_limit_includes_a_full_dock_view() {
    let mut buttons = Buttons::default();
    let mut menu = Menu::default();
    for _ in 0..MAX_BUTTONS {
        buttons
            .push(Button {
                icon: Icon::App(Text::new(&"a".repeat(MAX_APP_ID)).unwrap()),
                action: Some(Action::Plugin(u16::MAX)),
            })
            .unwrap();
    }
    for _ in 0..MAX_MENU {
        menu.push(MenuItem {
            label: Text::new(&"b".repeat(MAX_LABEL)).unwrap(),
            action: Action::Plugin(u16::MAX),
        })
        .unwrap();
    }
    let mut view = DockView::new(Text::new(&"c".repeat(MAX_TOOLTIP)).unwrap(), buttons, menu).unwrap();
    let title = || Text::new(&"d".repeat(MAX_TITLE)).unwrap();
    view.card = Some(Card {
        title: title(),
        subtitle: Some(title()),
        app: Some(Text::new(&"e".repeat(MAX_APP_ID)).unwrap()),
        art: Some(Art::new(MAX_ART_SIDE, &[7; MAX_ART_SIDE * MAX_ART_SIDE * 3]).unwrap()),
        action: Some(Action::Plugin(u16::MAX)),
    });
    let old = Version::V01.message(Route::DockView {
        revision: Number::MAX,
        view: Some(view.clone()),
    });
    let message = Version::V02.message(Route::DockView {
        revision: Number::MAX,
        view: Some(view),
    });
    let mut frame = [0; HEADER + MAX_FRAME];
    assert_eq!(encode(&old, &mut frame).unwrap(), frame.len() - 1);
    assert_eq!(decode(&frame[..frame.len() - 1]), Ok(old));
    assert_eq!(encode(&message, &mut frame).unwrap(), frame.len());
    assert_eq!(decode(&frame).unwrap(), message);
    frame[HEADER] += 1;
    assert_eq!(decode(&frame), Err(Error::Version));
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
        })
        .unwrap();
    buttons
        .push(Button {
            icon: Icon::Pause,
            action: Some(Action::Plugin(2)),
        })
        .unwrap();
    let mut menu = Menu::default();
    for (label, action) in [
        ("Previous track", Action::Plugin(3)),
        ("Next track", Action::Plugin(4)),
        ("Open Now", Action::OpenNow),
    ] {
        menu.push(MenuItem {
            label: Text::new(label).unwrap(),
            action,
        })
        .unwrap();
    }
    let view = DockView::new(
        Text::new("Everything in Its Right Place - Radiohead").unwrap(),
        buttons,
        menu,
    )
    .unwrap();
    let message = Message::V01(Route::DockView {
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
    assert_eq!(item.label.as_str(), "Open Now");
    assert_eq!(item.action, Action::OpenNow);
}

#[test]
fn card_parts_come_before_the_buttons() {
    let mut buttons = Buttons::default();
    buttons
        .push(Button {
            icon: Icon::Pause,
            action: Some(Action::Plugin(2)),
        })
        .unwrap();
    let mut view = DockView::new(Text::new("Track").unwrap(), buttons, Menu::default()).unwrap();
    assert_eq!((view.parts(), view.action_at(0)), (1, Some(Action::Plugin(2))));
    view.card = Some(Card {
        title: Text::new("Track").unwrap(),
        subtitle: None,
        app: None,
        art: None,
        action: Some(Action::OpenNow),
    });
    assert_eq!(view.parts(), 2);
    assert_eq!(view.action_at(0), Some(Action::OpenNow));
    assert_eq!(view.action_at(1), Some(Action::Plugin(2)));
    assert_eq!(view.action_at(2), None);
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

    let old = Message::V01(Route::Activated {
        id: Number::MIN,
        accepted: true,
    });
    let len = encode(&old, &mut frame).unwrap();
    assert_eq!(&frame[..len], &[11, 0, 0, 0, 1, 5, 1, 0, 0, 0, 0, 0, 0, 0, 1]);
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
fn v02_scroll_and_attention_have_their_own_tags() {
    let mut frame = [0; HEADER + MAX_FRAME];
    for steps in [i16::MIN, -1, 1, i16::MAX] {
        let message = Message::V02(Route02::Scroll {
            id: Number::MIN,
            revision: Number::MAX,
            action: 0x1234,
            notches: NonZeroI16::new(steps).unwrap(),
        });
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(len, 26);
        assert_eq!(frame[HEADER..HEADER + 2], [2, 7]);
        assert_eq!(frame[len - 2..len], steps.to_le_bytes());
        assert_eq!(decode(&frame[..len]), Ok(message));
        frame[HEADER] = 1;
        assert_eq!(decode(&frame[..len]), Err(Error::Tag));
        frame[HEADER] = 2;
        frame[len - 2..len].fill(0);
        assert_eq!(decode(&frame[..len]), Err(Error::Number));
    }
    for active in [true, false] {
        let message = Message::V02(Route02::Attention { active });
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(&frame[..len], &[3, 0, 0, 0, 2, 8, u8::from(active)]);
        assert_eq!(decode(&frame[..len]), Ok(message));
        frame[HEADER] = 1;
        assert_eq!(decode(&frame[..len]), Err(Error::Tag));
        frame[HEADER] = 2;
        frame[len - 1] = 2;
        assert_eq!(decode(&frame[..len]), Err(Error::Tag));
    }
}

#[test]
fn v02_dock_parts_support_timer_glyphs_labels_and_scroll() {
    let mut frame = [0; HEADER + MAX_FRAME];
    for icon in [Icon::Timer, Icon::Label(Text::new("179:59").unwrap())] {
        let mut buttons = Buttons::default();
        buttons
            .push(Button {
                icon,
                action: Some(Action::Scroll(1)),
            })
            .unwrap();
        let mut view = DockView::new(Text::new("Timer").unwrap(), buttons, Menu::default()).unwrap();
        let route = Route::DockView {
            revision: Number::MIN,
            view: Some(view.clone()),
        };
        let message = Version::V02.message(route.clone());
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(decode(&frame[..len]), Ok(message));
        frame[HEADER] = 1;
        assert_eq!(decode(&frame[..len]), Err(Error::Tag));
        assert_eq!(encode(&Version::V01.message(route), &mut frame), Err(Error::Tag));
        view.card = Some(Card {
            title: Text::new("Countdown").unwrap(),
            subtitle: None,
            app: None,
            art: None,
            action: Some(Action::Scroll(2)),
        });
        view.set_timer_card_icon(true);
        let message = Version::V02.message(Route::DockView {
            revision: Number::MIN,
            view: Some(view),
        });
        let len = encode(&message, &mut frame).unwrap();
        assert_eq!(decode(&frame[..len]), Ok(message));
    }
}

#[test]
fn v02_scroll_uses_the_pending_request_and_attention_is_independent() {
    use wisp_plugin_api::lifecycle::{Disposition, Host, HostEvent, Plugin, PluginEvent};
    let mut host = Host::starting_with(Version::V02, 7, 10);
    let mut plugin = Plugin::connected_with(Version::V02, 10);
    let init = host.connected(0, PluginId::parse("test@wisp").unwrap()).unwrap();
    let PluginEvent::Initialize(id) = plugin.received(1, 10, "test@wisp", init).unwrap() else {
        panic!("expected initialize");
    };
    let reply = plugin.reply(1, id, true).unwrap();
    assert!(matches!(host.received(7, 2, reply), Ok(HostEvent::Initialized)));
    let attention = Message::V02(Route02::Attention { active: true });
    assert!(matches!(host.received(7, 2, attention.clone()), Err(Error::State)));
    let HostEvent::View(revision, _) = host.received(7, 3, plugin.view(None).unwrap()).unwrap() else {
        panic!("expected view");
    };
    let notches = NonZeroI16::new(-5).unwrap();
    let scroll = host.scroll(revision, 9, notches, 4, 10).unwrap().unwrap();
    let PluginEvent::Scroll {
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
    assert!(matches!(host.received(7, 5, attention), Ok(HostEvent::Attention(true))));
    assert!(matches!(
        host.received(7, 6, Message::V01(Route::Activated { id, accepted: true })),
        Err(Error::Version)
    ));
    assert!(matches!(
        host.received(7, 6, plugin.reply(6, id, true).unwrap()),
        Ok(HostEvent::Replied(Disposition::Replied(actual))) if actual == id
    ));
    assert!(matches!(
        host.received(7, 7, plugin.attention(false).unwrap()),
        Ok(HostEvent::Attention(false))
    ));
    assert!(host.close(7).is_none());
}

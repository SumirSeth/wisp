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

fn route() -> impl Strategy<Value = Route> {
    prop_oneof![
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
    let message = Message::V01(Route::DockView {
        revision: Number::MAX,
        view: Some(view),
    });
    let mut frame = [0; HEADER + MAX_FRAME];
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

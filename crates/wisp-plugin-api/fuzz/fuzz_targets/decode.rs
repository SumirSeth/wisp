#![no_main]

use libfuzzer_sys::fuzz_target;
use wisp_plugin_api::{
    Action, Badge, Button, Buttons, DockView, Error, Graph, HEADER, HoverCard, HoverRow, Icon, MAX_FRAME, Menu,
    Message, Number, PROGRESS_STEPS, Route, Section, Text, decode, encode,
};

fuzz_target!(|input: &[u8]| {
    // Check arbitrary input and also reach the payload decoder with a valid
    // length prefix even if the mutation engine has never seen a valid frame.
    check(input);
    if input.len() >= 4 {
        // A view carrying every hover and badge field, so mutations around
        // them stay reachable.
        let count = u16::from_le_bytes([input[0], input[1]]);
        let fraction = u16::from_le_bytes([input[2], input[3]]) % (PROGRESS_STEPS + 1);
        let mut buttons = Buttons::default();
        buttons
            .push(Button {
                icon: Icon::Label(Text::new("4:58").unwrap()),
                action: Some(Action::OpenApp(input[0])),
                scroll: Some(count),
                badge: Some(Badge::Count(count)),
                graph: Some(Graph::new(&[input[0] % 101, count as u8 % 101]).unwrap()),
            })
            .unwrap();
        let mut hover = HoverCard::new(Text::new("Ends at 16:36").unwrap());
        hover
            .push(HoverRow::Progress {
                label: Text::new("Time left").unwrap(),
                fraction,
            })
            .unwrap();
        hover
            .push(HoverRow::IconText {
                icon: Icon::Custom(count),
                text: Text::new("Running").unwrap(),
            })
            .unwrap();
        let time = u32::from_le_bytes([input[0], input[1], input[2], input[3]]);
        hover
            .push(HoverRow::Line {
                text: Text::new("M83").unwrap(),
            })
            .unwrap();
        hover
            .push(HoverRow::Timeline {
                position_ms: time / 2,
                duration_ms: time.max(1),
                playing: input[0] % 2 == 0,
            })
            .unwrap();
        hover
            .push(HoverRow::Text {
                label: Text::new("Total").unwrap(),
                value: Text::new("25:00").unwrap(),
            })
            .unwrap();
        let mut view = DockView::new(Text::new("Focus Timer").unwrap(), buttons, Menu::default()).unwrap();
        view.hover = Some(hover);
        view.badge = Some(Badge::Dot);
        let message = Message::V01(Route::DockView {
            section: Section::FIRST,
            revision: Number::MIN,
            view: Some(view),
        });
        let mut frame = [0; HEADER + MAX_FRAME];
        let len = encode(&message, &mut frame).unwrap();
        check(&frame[..len]);
    }
    if (2..=MAX_FRAME).contains(&input.len()) {
        let mut frame = [0; HEADER + MAX_FRAME];
        frame[..HEADER].copy_from_slice(&(input.len() as u32).to_le_bytes());
        let len = HEADER + input.len();
        frame[HEADER..len].copy_from_slice(input);
        check(&frame[..len]);
        frame[HEADER] = 1;
        check(&frame[..len]);
        // Exercise each parser even when mutations never generate its route tag.
        for route in 1..=24 {
            frame[HEADER + 1] = route;
            check(&frame[..len]);
        }
        frame[HEADER + 1] = 25 + input[0] % 231;
        assert_eq!(decode(&frame[..len]), Err(Error::UnknownRoute(frame[HEADER + 1])));
        assert_eq!(decode(&frame[..len - 1]), Err(Error::Length));
        // A bounded Now tile with every field variant, then a notification.
        let tile = [
            1,
            13,
            input[0] % wisp_plugin_api::MAX_TILES as u8,
            1,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            1,
            0,
            1,
            b'T',
            2,
            1,
            b'9',
            1,
            7,
            0,
            1,
        ];
        if input.len() >= tile.len() {
            frame[..HEADER].copy_from_slice(&(tile.len() as u32).to_le_bytes());
            frame[HEADER..HEADER + tile.len()].copy_from_slice(&tile);
            check(&frame[..HEADER + tile.len()]);
        }
        let notice = [1, 16, 0, 1, b'N', 0, 1, b'B', 1, 3, 0];
        frame[..HEADER].copy_from_slice(&(notice.len() as u32).to_le_bytes());
        frame[HEADER..HEADER + notice.len()].copy_from_slice(&notice);
        check(&frame[..HEADER + notice.len()]);
        // Reach every setting value tag with a valid key and length framing.
        for tag in 0..=5u8 {
            let mut payload = vec![1, 6, 1, 1, 0, b'k', tag];
            match tag {
                0 => payload.push(1),
                1 => payload.extend_from_slice(&[0; 8]),
                _ => {
                    payload.extend_from_slice(&2u16.to_le_bytes());
                    payload.extend_from_slice(b"ab");
                }
            }
            frame[..HEADER].copy_from_slice(&(payload.len() as u32).to_le_bytes());
            frame[HEADER..HEADER + payload.len()].copy_from_slice(&payload);
            check(&frame[..HEADER + payload.len()]);
        }
        // Shortcut requests and replies carry one number, and a request also
        // carries the shortcut index.
        for payload in [
            &[1, 11, 1, 0, 0, 0, 0, 0, 0, 0, 2][..],
            &[1, 12, 1, 0, 0, 0, 0, 0, 0, 0][..],
        ] {
            frame[..HEADER].copy_from_slice(&(payload.len() as u32).to_le_bytes());
            frame[HEADER..HEADER + payload.len()].copy_from_slice(payload);
            check(&frame[..HEADER + payload.len()]);
        }
        // Seed a bare-keyword query and vary its ID.
        let query = [12, 0, 0, 0, 1, 17, input[0] | 1, input[1], 0, 0, 0, 0, 0, 0, 0, 0];
        check(&query);
        // Supply valid framing and a bounded side to reach the icon pixel checks.
        for (tag, channels) in [(0, 1), (1, 4)] {
            let side = input[0] as usize % wisp_plugin_api::MAX_ICON_SIDE + 1;
            let pixel_len = side * side * channels;
            if let Some(pixels) = input.get(..pixel_len) {
                let payload = 6 + pixel_len;
                frame[..HEADER].copy_from_slice(&(payload as u32).to_le_bytes());
                frame[HEADER..HEADER + 6].copy_from_slice(&[1, 10, input[0], input[1], tag, side as u8]);
                frame[HEADER + 6..HEADER + payload].copy_from_slice(pixels);
                check(&frame[..HEADER + payload]);
            }
        }
    }
});

fn check(input: &[u8]) {
    if let Ok(message) = decode(input) {
        let mut output = [0; HEADER + MAX_FRAME];
        let len = encode(&message, &mut output).unwrap();
        assert_eq!(input, &output[..len]);
    }
}

#![no_main]

use libfuzzer_sys::fuzz_target;
use wisp_plugin_api::{HEADER, MAX_FRAME, decode, encode};

fuzz_target!(|input: &[u8]| {
    // Check arbitrary input and also reach the payload decoder with a valid
    // length prefix even if the mutation engine has never seen a valid frame.
    check(input);
    if (2..=MAX_FRAME).contains(&input.len()) {
        let mut frame = [0; HEADER + MAX_FRAME];
        frame[..HEADER].copy_from_slice(&(input.len() as u32).to_le_bytes());
        let len = HEADER + input.len();
        frame[HEADER..len].copy_from_slice(input);
        check(&frame[..len]);
        frame[HEADER] = 1;
        check(&frame[..len]);
        // Exercise each parser even when mutations never generate its route tag.
        for route in 1..=12 {
            frame[HEADER + 1] = route;
            check(&frame[..len]);
        }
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

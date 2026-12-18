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
        // Reach the new fixed-width payloads with arbitrary field values.
        let route = match input.len() {
            22 => 7,
            3 => 8,
            _ => return,
        };
        frame[HEADER + 1] = route;
        check(&frame[..len]);
    }
});

fn check(input: &[u8]) {
    if let Ok(message) = decode(input) {
        let mut output = [0; HEADER + MAX_FRAME];
        let len = encode(&message, &mut output).unwrap();
        assert_eq!(input, &output[..len]);
    }
}

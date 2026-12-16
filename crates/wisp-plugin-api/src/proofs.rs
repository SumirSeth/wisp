use super::*;
use crate::lifecycle::{Disposition, Host, HostEvent, Plugin, PluginEvent, Revision};

#[kani::proof]
fn header_accepts_only_the_declared_range() {
    let raw: u32 = kani::any();
    let result = payload_len(raw.to_le_bytes());
    if (2..=MAX_FRAME as u32).contains(&raw) {
        assert_eq!(result, Ok(raw as usize));
    } else {
        assert_eq!(result, Err(Error::Length));
    }
}

#[kani::proof]
#[kani::unwind(64)]
fn arbitrary_short_frames_are_safe_and_canonical() {
    let bytes: [u8; 32] = kani::any();
    let len: usize = kani::any_where(|len| *len <= bytes.len());
    if let Ok(message) = decode(&bytes[..len]) {
        let mut output = [0; 32];
        let written = encode(&message, &mut output).unwrap();
        assert_eq!(&bytes[..len], &output[..written]);
    }
}

#[kani::proof]
#[kani::unwind(16)]
fn fixed_routes_round_trip_for_all_ids_flags_and_actions() {
    let id = Number::new(kani::any_where(|id| *id != 0)).unwrap();
    let revision = Number::new(kani::any_where(|id| *id != 0)).unwrap();
    let route = match kani::any_where::<u8>(|tag| *tag < 4) {
        0 => Route::Initialized { id },
        1 => Route::DockView { revision, view: None },
        2 => Route::Activate {
            id,
            revision,
            action: kani::any(),
        },
        _ => Route::Activated {
            id,
            accepted: kani::any(),
        },
    };
    let message = Message::V01(route);
    let mut output = [0; 24];
    let len = encode(&message, &mut output).unwrap();
    assert_eq!(decode(&output[..len]).unwrap(), message);
    let size: usize = kani::any_where(|size| *size <= output.len());
    assert_eq!(encode(&message, &mut output[..size]).is_ok(), size >= len);
}

#[kani::proof]
#[kani::unwind(16)]
fn checked_text_validates_every_two_byte_input() {
    let bytes: [u8; 2] = kani::any();
    if let Ok(text) = core::str::from_utf8(&bytes) {
        let candidate = Text::<2>::new(text);
        if text.chars().any(char::is_control) {
            assert_eq!(candidate, Err(Error::Text));
        } else {
            assert_eq!(candidate.unwrap().as_str().as_bytes(), &bytes);
        }
        assert_eq!(Text::<1>::new(text), Err(Error::Text));
    }
}

#[kani::proof]
#[kani::unwind(20)]
fn lifecycle_generation_and_single_disposition() {
    let generation: u64 = kani::any();
    let mut host = Host::starting(generation, 10);
    let mut plugin = Plugin::connected(10);
    let init = host.connected(0, PluginId::parse("a@b").unwrap()).unwrap();
    let PluginEvent::Initialize(id) = plugin.received(0, 10, "a@b", init).unwrap() else {
        unreachable!()
    };
    host.received(generation, 1, plugin.reply(1, id, true).unwrap())
        .ok()
        .unwrap();
    let view = plugin.view(None).unwrap();
    assert!(matches!(
        host.received(generation ^ 1, 2, view.clone()),
        Err(Error::Stale)
    ));
    let HostEvent::View(revision, _) = host.received(generation, 2, view).ok().unwrap() else {
        unreachable!()
    };
    assert_eq!(
        revision,
        Revision {
            generation,
            number: Number::MIN
        }
    );
    let action = host.activate(revision, kani::any(), 3, 10).unwrap().unwrap();
    let PluginEvent::Activate { id, .. } = plugin.received(3, 10, "a@b", action).unwrap() else {
        unreachable!()
    };
    let reply = plugin.reply(5, id, true).unwrap();
    assert!(host.activate(revision, 0, 5, 10).unwrap().is_none());
    match kani::any_where::<u8>(|case| *case < 3) {
        0 => {
            assert!(
                matches!(host.received(generation, 5, reply.clone()), Ok(HostEvent::Replied(Disposition::Replied(got))) if got == id)
            );
            assert!(matches!(host.received(generation, 6, reply), Err(Error::State)));
            assert_eq!(host.close(6), None);
        }
        1 => {
            assert_eq!(host.close(5), Some(Disposition::Canceled(id)));
            assert!(matches!(host.received(generation, 6, reply), Err(Error::State)));
        }
        _ => {
            assert!(matches!(host.received(generation, 10, reply), Err(Error::Deadline)));
            assert_eq!(host.close(10), Some(Disposition::TimedOut(id)));
        }
    }
    assert_eq!(host.close(11), None);
}

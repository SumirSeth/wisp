use super::*;
use crate::lifecycle::{Disposition, Host, HostEvent, Plugin, PluginEvent};

#[kani::proof]
fn header_accepts_only_the_declared_range() {
    let raw: u32 = kani::any();
    let result = payload_len(raw.to_le_bytes());
    if (2..=MAX_FRAME as u32).contains(&raw) {
        assert!(result == Ok(raw as usize));
    } else {
        assert!(result == Err(Error::Length));
    }
}

fn number() -> Number {
    let value: u64 = kani::any();
    kani::assume(value != 0);
    Number::new(value).unwrap()
}

fn section() -> Section {
    let index: u8 = kani::any();
    kani::assume((index as usize) < MAX_SECTIONS);
    Section::new(index).unwrap()
}

fn round_trip<const N: usize>(message: Message) {
    let mut output = [0; N];
    let len = encode(&message, &mut output).ok().unwrap();
    assert!(len == N);
    assert!(decode(&output).ok().unwrap() == message);
    assert!(encode(&message, &mut output[..N - 1]).is_err());
}

#[kani::proof]
#[kani::unwind(12)]
fn initialized_round_trip() {
    round_trip::<14>(Message::V01(Route::Initialized { id: number() }));
}

#[kani::proof]
#[kani::unwind(12)]
fn activate_round_trip() {
    round_trip::<25>(Message::V01(Route::Activate {
        section: section(),
        id: number(),
        revision: number(),
        action: kani::any(),
    }));
}

#[kani::proof]
#[kani::unwind(12)]
fn activated_round_trip() {
    round_trip::<16>(Message::V01(Route::Activated {
        section: section(),
        id: number(),
        accepted: kani::any(),
    }));
}

#[kani::proof]
#[kani::unwind(12)]
fn scroll_round_trip() {
    let steps: i16 = kani::any();
    kani::assume(steps != 0);
    round_trip::<27>(Message::V01(Route::Scroll {
        section: section(),
        id: number(),
        revision: number(),
        action: kani::any(),
        notches: core::num::NonZeroI16::new(steps).unwrap(),
    }));
}

#[kani::proof]
#[kani::unwind(12)]
fn attention_round_trip() {
    let active: bool = kani::any();
    round_trip::<8>(Message::V01(Route::Attention {
        section: section(),
        active,
    }));
    let invalid = [4, 0, 0, 0, 1, 8, 0, 2];
    assert!(matches!(decode(&invalid), Err(Error::Tag)));
}

#[kani::proof]
#[kani::unwind(12)]
fn shortcut_round_trip() {
    let id = number();
    let shortcut: u8 = kani::any();
    round_trip::<15>(Message::V01(Route::Shortcut { id, shortcut }));
    round_trip::<14>(Message::V01(Route::ShortcutDone { id }));
}

#[kani::proof]
#[kani::unwind(4)]
fn checked_text_validates_every_two_byte_input() {
    let bytes: [u8; 2] = kani::any();
    if let Ok(text) = core::str::from_utf8(&bytes) {
        let candidate = Text::<2>::new(text);
        if text.chars().any(char::is_control) {
            assert!(candidate == Err(Error::Text));
        } else {
            assert!(candidate.ok().unwrap().as_str().as_bytes() == bytes);
        }
        assert!(Text::<1>::new(text) == Err(Error::Text));
    }
}

fn fixture_id() -> PluginId {
    let mut bytes = [0; MAX_ID];
    bytes[..3].copy_from_slice(b"a@b");
    PluginId { bytes, len: 3 }
}

#[kani::proof]
#[kani::unwind(12)]
fn companion_rejects_duplicate_and_expired_requests() {
    let mut plugin = Plugin::connected(4);
    let id = Number::MIN;
    let initialize = || {
        Message::V01(Route::Initialize {
            id,
            plugin: fixture_id(),
        })
    };
    assert!(matches!(
        plugin.received(4, 8, "a@b", initialize()),
        Err(Error::Deadline)
    ));
    assert!(
        matches!(plugin.received(1, 8, "a@b", initialize()), Ok(PluginEvent::Initialize(request)) if request == id)
    );
    assert!(matches!(plugin.reply(4, id, true), Err(Error::Deadline)));
    assert!(plugin.reply(2, id, true).is_ok());
    assert!(plugin.view(None).is_ok());
    let request = number();
    kani::assume(request > id);
    let target = number();
    let action = || {
        Message::V01(Route::Activate {
            section: Section::FIRST,
            id: request,
            revision: target,
            action: 1,
        })
    };
    assert!(matches!(plugin.received(8, 8, "a@b", action()), Err(Error::Deadline)));
    assert!(
        matches!(plugin.received(4, 8, "a@b", action()), Ok(PluginEvent::Activate { id: accepted, current, .. }) if accepted == request && current == (target == Number::MIN))
    );
    assert!(plugin.reply(7, request, true).is_ok());
    assert!(matches!(plugin.received(7, 8, "a@b", action()), Err(Error::State)));
}

#[kani::proof]
#[kani::unwind(12)]
fn section_revisions_are_independent() {
    let mut host = Host::starting(1, 10);
    host.connected(0, fixture_id()).ok().unwrap();
    host.received(1, 1, Message::V01(Route::Initialized { id: Number::MIN }))
        .ok()
        .unwrap();
    // Symbolic indices into the fixed revision table push CBMC past the
    // proof's memory budget, so exercise two distinct concrete slots instead.
    let first = Section::FIRST;
    let second = Section::new(1).unwrap();
    let revision = number();
    let view = |section| {
        Message::V01(Route::DockView {
            section,
            revision,
            view: None,
        })
    };
    let HostEvent::View(observed, _) = host.received(1, 2, view(first)).ok().unwrap() else {
        unreachable!()
    };
    assert!(matches!(host.received(1, 3, view(second)), Ok(HostEvent::View(..))));
    assert!(matches!(host.received(1, 3, view(first)), Err(Error::State)));
    assert!(
        matches!(host.activate(observed, 9, 4, 10), Ok(Some(Message::V01(Route::Activate { section, .. }))) if section == first)
    );
    assert!(matches!(
        host.received(
            1,
            5,
            Message::V01(Route::Activated {
                section: second,
                id: Number::new(2).unwrap(),
                accepted: true,
            })
        ),
        Err(Error::State)
    ));
}

#[kani::proof]
fn unknown_route_requires_a_valid_frame() {
    let tag: u8 = kani::any();
    kani::assume(tag == 0 || tag > 24);
    let data: u8 = kani::any();
    let mut frame = [3, 0, 0, 0, 1, tag, data];
    assert!(matches!(decode(&frame), Err(Error::UnknownRoute(got)) if got == tag));
    assert!(matches!(decode(&frame[..6]), Err(Error::Length)));
    frame[HEADER] = 2;
    assert!(matches!(decode(&frame), Err(Error::Version)));
}

#[kani::proof]
fn notification_activate_round_trip() {
    round_trip::<16>(Message::V01(Route::NotificationActivate {
        id: number(),
        action: kani::any(),
    }));
}

#[kani::proof]
fn notification_activated_round_trip() {
    round_trip::<15>(Message::V01(Route::NotificationActivated {
        id: number(),
        accepted: kani::any(),
    }));
}

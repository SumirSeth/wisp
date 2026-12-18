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

// --- Now tiles and notifications ---

#[kani::proof]
#[kani::unwind(8)]
fn tile_fields_round_trip() {
    let case: u8 = kani::any();
    kani::assume(case < 3);
    let icon = if kani::any() {
        Some(Icon::Custom(kani::any()))
    } else {
        None
    };
    let action = if kani::any() { Some(kani::any()) } else { None };
    let tile = Tile {
        icon,
        label: Text::new("Timer").unwrap(),
        state: match case {
            0 => TileState::Off,
            1 => TileState::On,
            _ => TileState::Value(Text::new("12:30").unwrap()),
        },
        action,
        enabled: kani::any(),
    };
    let mut bytes = [0; 23];
    let mut output = Output {
        bytes: &mut bytes,
        written: 0,
    };
    output.tile(&tile).ok().unwrap();
    let written = output.written;
    assert!(
        written
            == 11
                + 3 * usize::from(tile.icon.is_some())
                + 7 * usize::from(matches!(tile.state, TileState::Value(_)))
                + 2 * usize::from(tile.action.is_some())
    );
    let mut input = Input(&bytes[..written]);
    let decoded = input.tile().ok().unwrap();
    assert!(decoded == tile && input.0.is_empty());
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
fn lifecycle_generation_and_single_disposition() {
    let generation: u64 = kani::any();
    let mut host = Host::starting(generation, 10);
    let init = host.connected(0, fixture_id()).ok().unwrap();
    let Message::V01(Route::Initialize { id, .. }) = init else {
        unreachable!()
    };
    assert!(matches!(
        host.received(generation, 1, Message::V01(Route::Initialized { id })),
        Ok(HostEvent::Initialized)
    ));
    let view = || {
        Message::V01(Route::DockView {
            section: Section::FIRST,
            revision: Number::MIN,
            view: None,
        })
    };
    assert!(matches!(host.received(generation ^ 1, 2, view()), Err(Error::Stale)));
    let HostEvent::View(revision, _) = host.received(generation, 2, view()).ok().unwrap() else {
        unreachable!()
    };
    assert!(revision.generation == generation && revision.number == Number::MIN);
    assert!(matches!(host.received(generation, 2, view()), Err(Error::State)));
    let action = host.activate(revision, kani::any(), 3, 10).ok().flatten().unwrap();
    let Message::V01(Route::Activate { id, .. }) = action else {
        unreachable!()
    };
    let reply = || {
        Message::V01(Route::Activated {
            section: Section::FIRST,
            id,
            accepted: true,
        })
    };
    assert!(matches!(host.activate(revision, 0, 5, 10), Ok(None)));
    let case: u8 = kani::any();
    kani::assume(case < 3);
    match case {
        0 => {
            assert!(
                matches!(host.received(generation, 5, reply()), Ok(HostEvent::Replied(Disposition::Replied(got))) if got == id)
            );
            assert!(matches!(host.received(generation, 6, reply()), Err(Error::State)));
            assert!(host.close(6).is_none());
        }
        1 => {
            assert!(host.close(5) == Some(Disposition::Canceled(id)));
            assert!(matches!(host.received(generation, 6, reply()), Err(Error::State)));
        }
        _ => {
            assert!(matches!(host.received(generation, 10, reply()), Err(Error::Deadline)));
            assert!(host.close(10) == Some(Disposition::TimedOut(id)));
        }
    }
    assert!(host.close(11).is_none());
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
    let first = section();
    let second = section();
    kani::assume(first != second);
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

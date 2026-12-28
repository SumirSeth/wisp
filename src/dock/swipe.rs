//! A card's swipe: a sideways drag that runs its previous or next action.
//!
//! Pure decisions only. `Dock` feeds the pointer travel and hold time in, and
//! draws what [`look`] describes. Keeping them here makes the threshold, the
//! axis for each dock edge, and the press's three outcomes testable without a
//! window.

use std::time::Duration;

use super::motion::REORDER_HOLD;
use wisp_plugin_api::Swipe;

/// The share of the card's slot a drag must cross, on release, to run its
/// skip. Below it the cover returns to rest.
pub const THRESHOLD: f32 = 0.4;

/// How much a held card grows while it waits to be reordered.
pub const LIFT: f32 = 0.04;

/// Which way a drag offers to skip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Previous,
    Next,
}

/// What a press that moved has become.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// Moved less than the system's drag threshold: still a click.
    Click,
    /// Past the drag threshold before the hold: the cover follows.
    Swipe,
    /// Held still past [`REORDER_HOLD`]: reorders the section as before.
    Reorder,
}

/// Classifies a press from how far it moved and how long it was held.
pub fn gesture(travel: f32, drag_threshold: f32, held: Duration) -> Gesture {
    if travel.abs() < drag_threshold {
        Gesture::Click
    } else if held >= REORDER_HOLD {
        Gesture::Reorder
    } else {
        Gesture::Swipe
    }
}

/// The skip a drag toward `delta` offers, given the card's actions.
///
/// Along a bottom dock, dragging right uncovers Previous on the left. Down a
/// side dock the row runs vertically, so up is Previous and down is Next.
pub fn skip(delta: f32, vertical: bool, swipe: &Swipe) -> Option<Skip> {
    if delta == 0.0 {
        return None;
    }
    let previous = (delta > 0.0) != vertical;
    if previous {
        swipe.previous.map(|_| Skip::Previous)
    } else {
        swipe.next.map(|_| Skip::Next)
    }
}

/// The plugin action a skip runs, if the card offers it.
pub fn action(skip: Skip, swipe: &Swipe) -> Option<u16> {
    match skip {
        Skip::Previous => swipe.previous,
        Skip::Next => swipe.next,
    }
}

/// The chevron an [`SwipeKind::Items`] card shows for `skip`, pointing toward
/// the content the swipe brings in. Along a bottom dock Previous comes from the
/// left and Next from the right; down a side they come from above and below.
pub fn chevron(skip: Skip, vertical: bool) -> &'static str {
    match (skip, vertical) {
        (Skip::Previous, false) => "\u{E76B}",
        (Skip::Next, false) => "\u{E76C}",
        (Skip::Previous, true) => "\u{E70E}",
        (Skip::Next, true) => "\u{E70D}",
    }
}

/// Whether a release at `delta` has crossed [`THRESHOLD`] of `slot`.
pub fn crossed(delta: f32, slot: f32) -> bool {
    slot > 0.0 && delta.abs() >= THRESHOLD * slot
}

/// The card's scale at lift `level`, from 1 at rest to 1 + [`LIFT`].
pub fn lift_scale(level: f32) -> f32 {
    1.0 + LIFT * level.clamp(0.0, 1.0)
}

/// Whether a swipe already following the pointer gives way to a reorder: the
/// press has been held, and the swipe has not crossed its threshold.
pub fn yields_to_hold(held: bool, crossed: bool) -> bool {
    held && !crossed
}

/// How the card and the glyph behind it look at `delta`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The card's offset from rest, kept inside its slot.
    pub offset: f32,
    /// The card's opacity: it fades as it leaves.
    pub cover: f32,
    /// The peeking glyph's opacity: it fades in as the cover uncovers it.
    pub glyph: f32,
}

/// Samples the card and glyph for a drag of `delta` in a slot of `slot` DIPs.
pub fn look(delta: f32, slot: f32) -> Look {
    if slot <= 0.0 {
        return Look {
            offset: 0.0,
            cover: 1.0,
            glyph: 0.0,
        };
    }
    let offset = delta.clamp(-slot, slot);
    let travel = (offset.abs() / slot).clamp(0.0, 1.0);
    Look {
        offset,
        cover: 1.0 - travel,
        glyph: travel,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both() -> Swipe {
        Swipe {
            previous: Some(1),
            next: Some(2),
            kind: wisp_plugin_api::SwipeKind::Tracks,
        }
    }

    #[test]
    fn a_short_move_is_a_click_and_a_held_drag_reorders() {
        assert_eq!(gesture(3.0, 4.0, Duration::ZERO), Gesture::Click);
        assert_eq!(gesture(-3.0, 4.0, Duration::from_secs(1)), Gesture::Click);
        assert_eq!(gesture(5.0, 4.0, Duration::ZERO), Gesture::Swipe);
        assert_eq!(
            gesture(5.0, 4.0, REORDER_HOLD - Duration::from_millis(1)),
            Gesture::Swipe
        );
        assert_eq!(gesture(5.0, 4.0, REORDER_HOLD), Gesture::Reorder);
    }

    #[test]
    fn a_lifted_card_grows_by_its_lift() {
        assert_eq!(lift_scale(0.0), 1.0);
        assert_eq!(lift_scale(1.0), 1.0 + LIFT);
        assert_eq!(lift_scale(0.5), 1.0 + LIFT / 2.0);
        assert_eq!(lift_scale(-1.0), 1.0);
        assert_eq!(lift_scale(2.0), 1.0 + LIFT);
    }

    #[test]
    fn a_bottom_dock_drags_right_for_previous_and_left_for_next() {
        assert_eq!(skip(10.0, false, &both()), Some(Skip::Previous));
        assert_eq!(skip(-10.0, false, &both()), Some(Skip::Next));
    }

    #[test]
    fn a_side_dock_drags_up_for_previous_and_down_for_next() {
        assert_eq!(skip(-10.0, true, &both()), Some(Skip::Previous));
        assert_eq!(skip(10.0, true, &both()), Some(Skip::Next));
    }

    #[test]
    fn a_direction_the_session_does_not_allow_offers_nothing() {
        let next_only = Swipe {
            previous: None,
            next: Some(2),
            ..both()
        };
        assert_eq!(skip(10.0, false, &next_only), None);
        assert_eq!(skip(-10.0, false, &next_only), Some(Skip::Next));
        assert_eq!(skip(0.0, false, &both()), None);
        assert_eq!(action(Skip::Previous, &both()), Some(1));
        assert_eq!(action(Skip::Next, &next_only), Some(2));
        assert_eq!(action(Skip::Previous, &next_only), None);
    }

    #[test]
    fn item_chevrons_point_the_way_the_content_comes_in() {
        assert_eq!(chevron(Skip::Previous, false), "\u{E76B}");
        assert_eq!(chevron(Skip::Next, false), "\u{E76C}");
        assert_eq!(chevron(Skip::Previous, true), "\u{E70E}");
        assert_eq!(chevron(Skip::Next, true), "\u{E70D}");
    }

    #[test]
    fn a_held_swipe_yields_unless_it_has_crossed() {
        assert!(yields_to_hold(true, false));
        assert!(!yields_to_hold(true, true));
        assert!(!yields_to_hold(false, false));
        assert!(!yields_to_hold(false, true));
    }

    #[test]
    fn the_threshold_is_a_share_of_the_slot() {
        assert!(!crossed(39.9, 100.0));
        assert!(crossed(40.0, 100.0));
        assert!(crossed(-40.0, 100.0));
        assert!(!crossed(100.0, 0.0));
    }

    #[test]
    fn the_cover_fades_out_as_the_glyph_fades_in() {
        assert_eq!(
            look(0.0, 40.0),
            Look {
                offset: 0.0,
                cover: 1.0,
                glyph: 0.0
            }
        );
        let half = look(20.0, 40.0);
        assert_eq!(half.offset, 20.0);
        assert_eq!((half.cover, half.glyph), (0.5, 0.5));
        let past = look(-80.0, 40.0);
        assert_eq!(past.offset, -40.0);
        assert_eq!((past.cover, past.glyph), (0.0, 1.0));
        assert_eq!(
            look(10.0, 0.0),
            Look {
                offset: 0.0,
                cover: 1.0,
                glyph: 0.0
            }
        );
    }
}

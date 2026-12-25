//! Eases what changed since the last paint: the page scrolls to its new place,
//! a new page fades in, and a switch slides over. Settings itself only ever
//! holds where things end up.

use crate::motion::{Curve, QUICK, Tween};
use std::collections::HashMap;
use std::time::Instant;

/// How much of a new page its first frame shows, so no frame is empty.
const ARRIVE: f32 = 0.4;

/// What the content area shows. Another place fades in instead of scrolling.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Place {
    pub page: usize,
    pub detail: Option<crate::plugins::Id>,
    pub tab: usize,
    pub welcome: Option<usize>,
    pub tour: bool,
    pub finding: bool,
}

pub(super) struct Moves {
    place: Option<Place>,
    scroll: Tween,
    arrival: Tween,
    switches: HashMap<String, Tween>,
    now: Instant,
}

impl Default for Moves {
    fn default() -> Self {
        Self {
            place: None,
            scroll: Tween::rest(0.),
            arrival: Tween::rest(1.),
            switches: HashMap::new(),
            now: Instant::now(),
        }
    }
}

impl Moves {
    /// Takes in what the next paint is to show.
    pub fn update<'a>(
        &mut self,
        now: Instant,
        place: Place,
        scroll: f32,
        switches: impl Iterator<Item = (&'a str, bool)>,
        animate: bool,
    ) {
        self.now = now;
        let stays = self.place == Some(place);
        if !stays {
            self.arrival = if self.place.is_some() && animate {
                Tween::new(now, ARRIVE, 1., QUICK, Curve::Enter)
            } else {
                Tween::settled(now, 1.)
            };
            self.place = Some(place);
            self.switches.clear();
        }
        let eased = |tween: &mut Tween, to: f32| {
            if !animate || !stays {
                *tween = Tween::settled(now, to);
            } else if tween.target() != to {
                tween.retarget(now, to, QUICK, Curve::Enter);
            }
        };
        eased(&mut self.scroll, scroll);
        if !animate {
            self.arrival.snap();
        }
        for (id, on) in switches {
            let to = f32::from(u8::from(on));
            match self.switches.get_mut(id) {
                Some(tween) => eased(tween, to),
                None => {
                    self.switches.insert(id.to_owned(), Tween::settled(now, to));
                }
            }
        }
    }

    /// Whether the next paint will differ from this one.
    pub fn active(&self) -> bool {
        [&self.scroll, &self.arrival]
            .into_iter()
            .chain(self.switches.values())
            .any(|tween| !tween.done(self.now))
    }

    pub fn scroll(&self) -> f32 {
        self.scroll.value(self.now)
    }

    pub fn arrival(&self) -> f32 {
        self.arrival.value(self.now)
    }

    /// How far a switch is towards on, from 0 to 1.
    pub fn switch(&self, id: &str, on: bool) -> f32 {
        self.switches
            .get(id)
            .map_or(f32::from(u8::from(on)), |tween| tween.value(self.now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: Place = Place {
        page: 1,
        detail: None,
        tab: 0,
        welcome: None,
        tour: false,
        finding: false,
    };

    #[test]
    fn a_page_scrolls_to_its_place_and_another_page_fades_in_at_its_own() {
        let start = Instant::now();
        let mut moves = Moves::default();
        let show = |moves: &mut Moves, now, page, scroll| {
            moves.update(now, Place { page, ..PLACE }, scroll, std::iter::empty(), true);
            (moves.scroll(), moves.arrival(), moves.active())
        };
        // The first page is simply there.
        assert_eq!(show(&mut moves, start, 1, 0.), (0., 1., false));
        assert_eq!(show(&mut moves, start, 1, 48.), (0., 1., true));
        let (halfway, _, _) = show(&mut moves, start + QUICK / 3, 1, 48.);
        assert!(halfway > 0. && halfway < 48.);
        // Another notch goes on from what shows.
        assert_eq!(show(&mut moves, start + QUICK / 3, 1, 96.).0, halfway);
        assert_eq!(show(&mut moves, start + QUICK * 2, 1, 96.), (96., 1., false));
        assert_eq!(show(&mut moves, start + QUICK * 2, 2, 20.), (20., ARRIVE, true));
        assert_eq!(show(&mut moves, start + QUICK * 3, 2, 20.), (20., 1., false));
    }

    #[test]
    fn a_switch_slides_only_when_it_is_flipped() {
        let start = Instant::now();
        let mut moves = Moves::default();
        let show = |moves: &mut Moves, now, on, animate| {
            moves.update(now, PLACE, 0., [("a", on)].into_iter(), animate);
            (moves.switch("a", on), moves.active())
        };
        assert_eq!(show(&mut moves, start, true, true), (1., false));
        assert_eq!(show(&mut moves, start, false, true), (1., true));
        assert_eq!(show(&mut moves, start + QUICK, false, true), (0., false));
        assert_eq!(show(&mut moves, start + QUICK, true, false), (1., false));
    }
}

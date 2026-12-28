//! Physical-pixel geometry and timing for the shared dock/launcher surface.
use windows::Win32::Foundation::RECT;

use crate::dock::logic::Edge;

/// How long the dock and launcher contents take to fade past each other and
/// the window to travel. Both land together, so the contents settle with the
/// glass they sit in. The size runs on a steep ease-out: most of the way at
/// once, then a soft landing. Its last frames move less than a pixel, so they
/// cost no resize.
fn length(opening: bool) -> std::time::Duration {
    use crate::motion::{SETTLE, TRAVEL};
    if opening { TRAVEL } else { SETTLE }
}

/// Where a morph is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clock {
    /// Progress of the cross-fade, 0 to 1.
    pub fade: f32,
    /// How far the window is from its start to its target size, 0 to 1.
    pub travel: f32,
    pub done: bool,
}

impl Clock {
    /// A morph that has come to rest. Without animations it starts here.
    pub const END: Self = Self {
        fade: 1.0,
        travel: 1.0,
        done: true,
    };
}

/// How long a morph takes to come to rest.
pub fn duration(opening: bool) -> f32 {
    length(opening).as_secs_f32() * 1000.0
}

/// `faded_ms` after the cross-fade began and `travelled_ms` after the window
/// set out. The two differ once the launcher's height changes along the way.
pub fn clock(faded_ms: f32, travelled_ms: f32, opening: bool) -> Clock {
    use crate::motion::Curve;
    let fade_t = faded_ms / duration(opening);
    let travel_t = travelled_ms / duration(opening);
    Clock {
        // One set of contents goes, then the other comes, within this one
        // fade. It eases out gently: on a steeper curve the dock's part would
        // pass in a frame or two, a blink. The first to go gets a fifth of
        // the time, and the one to stay the rest, landing softly.
        fade: 1.0 - (1.0 - fade_t.clamp(0.0, 1.0)).powi(3),
        // The window always lands, both ways, on the settling curve.
        travel: Curve::Enter.ease(travel_t),
        done: travel_t >= 1.0 && fade_t >= 1.0,
    }
}

/// The dock's and the launcher's opacity. Each starts and ends softly. They
/// overlap only while both are too faint to read as text over text, so the
/// glass is never seen empty.
pub fn fades(expanded: f32) -> (f32, f32) {
    let soft = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    (soft(1.0 - expanded / 0.54), soft((expanded - 0.36) / 0.64))
}

/// Whether a frame has to wait: the dock still shows through at
/// `dock_opacity` but is busy and cannot draw its row. A frame drawn
/// without the row blinks it off for one refresh.
pub fn waits_for_dock(dock_opacity: f32, dock_busy: bool) -> bool {
    dock_busy && dock_opacity > 0.0
}

/// The size of the dock's row in glass `glass` long, for a dock `rest` long.
/// The row is part of the glass: it spreads out and gathers in with it, and
/// comes to rest when it does.
pub fn row_scale(glass: f32, rest: f32) -> f32 {
    (glass / rest.max(1.0)).clamp(0.7, 1.15)
}

/// How far a cross-fade from `from` to `to` has got, on from the speed it had.
pub fn faded(from: f32, to: f32, ms: f32, opening: bool, momentum: Momentum) -> f32 {
    let length = duration(opening);
    let curve = (ms / length, clock(ms, ms, opening).fade, 3.0);
    crate::motion::carried(from, to, curve, momentum.fade * length).clamp(0.0, 1.0)
}

pub fn can_morph(visible: bool, hidden_fraction: f32) -> bool {
    visible && hidden_fraction <= 0.4
}

/// The window `travel` of the way from `from` to `to`, kept centred and on
/// the same bottom edge.
#[cfg(test)]
pub fn bounds(from: RECT, to: RECT, travel: f32) -> RECT {
    let (from, to) = (shape(from), shape(to));
    placed(std::array::from_fn(|i| {
        from[i] + (to[i] - from[i]) * travel.clamp(0.0, 1.0)
    }))
}

/// Width, height, centre and bottom edge: what a morph moves.
type Shape = [f32; 4];

fn shape(rect: RECT) -> Shape {
    [
        (rect.right - rect.left) as f32,
        (rect.bottom - rect.top) as f32,
        (rect.left + rect.right) as f32 / 2.0,
        rect.bottom as f32,
    ]
}

fn placed([width, height, centre, bottom]: Shape) -> RECT {
    let (width, height) = (width.round() as i32, height.round() as i32);
    let left = (centre - width as f32 / 2.0).round() as i32;
    let bottom = bottom.round() as i32;
    RECT {
        left,
        top: bottom - height,
        right: left + width,
        bottom,
    }
}

/// How fast a morph was moving when another took over, in pixels per
/// millisecond.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Momentum {
    window: Shape,
    /// Of the cross-fade, 0 to 1.
    pub fade: f32,
}

/// The way from one size to another, on from the speed the window had.
#[derive(Clone, Copy, Debug)]
pub struct Path {
    pub from: RECT,
    pub to: RECT,
    pub momentum: Momentum,
}

impl Path {
    fn shape_at(&self, ms: f32, opening: bool) -> Shape {
        let (from, to) = (shape(self.from), shape(self.to));
        let length = duration(opening);
        let t = (ms / length).clamp(0.0, 1.0);
        let curve = (t, crate::motion::enter(t), 5.0);
        std::array::from_fn(|i| crate::motion::carried(from[i], to[i], curve, self.momentum.window[i] * length))
    }

    pub fn at(&self, ms: f32, opening: bool) -> RECT {
        placed(self.shape_at(ms, opening))
    }

    pub fn momentum_at(&self, ms: f32, opening: bool) -> Momentum {
        let (now, next) = (self.shape_at(ms, opening), self.shape_at(ms + 1.0, opening));
        Momentum {
            window: std::array::from_fn(|i| next[i] - now[i]),
            fade: 0.0,
        }
    }
}

/// Both rendering and pointer coordinates use this bottom-centered offset.
#[cfg(test)]
pub fn content_offset(width: f32, height: f32, content_width: f32, content_height: f32) -> (f32, f32) {
    content_offset_on(Edge::Bottom, width, height, content_width, content_height)
}

/// Pins the launcher's content to the edge it grows from. Across the bottom
/// the content is centered and rests on the bottom; down a side it is pinned
/// to that side and centered vertically.
pub fn content_offset_on(edge: Edge, width: f32, height: f32, content_width: f32, content_height: f32) -> (f32, f32) {
    match edge {
        Edge::Bottom => ((width - content_width) / 2.0, height - content_height),
        Edge::Left => (0.0, (height - content_height) / 2.0),
        Edge::Right => (width - content_width, (height - content_height) / 2.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_waits_while_a_dock_that_shows_is_busy() {
        assert!(waits_for_dock(0.4, true));
        assert!(waits_for_dock(1.0, true));
        // Nothing of the dock shows: the frame needs nothing from it.
        assert!(!waits_for_dock(0.0, true));
        assert!(!waits_for_dock(0.4, false));
    }
    #[test]
    fn endpoints_and_reversal() {
        for scale in [1.0, 1.25] {
            let rect = |l: f32, t: f32, r: f32, b: f32| RECT {
                left: (l * scale) as i32,
                top: (t * scale) as i32,
                right: (r * scale) as i32,
                bottom: (b * scale) as i32,
            };
            let a = rect(200., 900., 1000., 956.);
            let b = rect(260., 400., 940., 956.);
            assert_eq!(bounds(a, b, 0.), a);
            assert_eq!(bounds(a, b, 1.), b);
            for t in [0., 0.25, 0.5, 0.75, 1.] {
                assert_eq!(bounds(a, b, t).bottom, bounds(b, a, 1. - t).bottom);
                let r = bounds(a, b, t);
                assert!((r.left + r.right - a.left - a.right).abs() <= 1);
                assert_eq!(r.bottom, a.bottom);
            }
        }
    }
    #[test]
    fn the_size_and_the_fade_land_together() {
        for opening in [true, false] {
            let mut last = 0.0;
            for ms in 0..=(duration(opening) as u32 + 50) {
                let c = clock(ms as f32, ms as f32, opening);
                assert!(c.travel >= last && c.travel <= 1.0);
                last = c.travel;
            }
            assert_eq!(clock(duration(opening), duration(opening), opening), Clock::END);
        }
    }
    #[test]
    fn a_morph_turned_around_keeps_its_momentum() {
        let dock = RECT {
            left: 200,
            top: 900,
            right: 1200,
            bottom: 956,
        };
        let launcher = RECT {
            left: 360,
            top: 500,
            right: 1040,
            bottom: 956,
        };
        let opening = Path {
            from: dock,
            to: launcher,
            momentum: Momentum::default(),
        };
        // From rest it is the plain curve.
        for ms in [0.0, 30.0, 90.0, 200.0] {
            assert_eq!(opening.at(ms, true), bounds(dock, launcher, clock(ms, ms, true).travel));
        }
        for turned in [7.0, 20.0, 60.0, 150.0, 200.0] {
            let closing = Path {
                from: opening.at(turned, true),
                to: dock,
                momentum: opening.momentum_at(turned, true),
            };
            assert_eq!(closing.at(0.0, false), opening.at(turned, true));
            assert_eq!(closing.at(duration(false), false), dock);
            // It never leaves the space between the two.
            for ms in 0..=duration(false) as i32 {
                let at = closing.at(ms as f32, false);
                assert!(at.top >= launcher.top && at.top <= dock.top, "{turned} {ms} {at:?}");
                assert_eq!(at.bottom, dock.bottom);
            }
        }
        // Early on it goes on opening for a moment before it turns.
        let closing = Path {
            from: opening.at(20.0, true),
            to: dock,
            momentum: opening.momentum_at(20.0, true),
        };
        assert!(closing.at(5.0, false).top < closing.from.top);
    }
    #[test]
    fn a_fade_turned_around_keeps_its_speed() {
        let rest = Momentum::default();
        for ms in [0.0, 50.0, 200.0] {
            assert_eq!(faded(0.0, 1.0, ms, true, rest), clock(ms, ms, true).fade);
        }
        for turned in [10.0, 40.0, 120.0] {
            let at = |ms| faded(0.0, 1.0, ms, true, rest);
            let momentum = Momentum {
                fade: at(turned + 1.0) - at(turned),
                ..rest
            };
            let back = |ms| faded(at(turned), 0.0, ms, false, momentum);
            assert_eq!(back(0.0), at(turned));
            assert_eq!(back(duration(false)), 0.0);
            // It leaves closer to that speed than a fade from rest would.
            let plain = faded(at(turned), 0.0, 1.0, false, rest) - at(turned);
            let step = back(1.0) - back(0.0);
            assert!(
                (step - momentum.fade).abs() < (plain - momentum.fade).abs(),
                "{turned} {step}"
            );
        }
    }
    #[test]
    fn a_morph_is_over_once_both_the_fade_and_the_size_are() {
        // The height changed 100 ms in: the fade ends on time, the size later.
        let at = |ms: f32| clock(ms, ms - 100.0, true);
        assert_eq!(at(duration(true)).fade, 1.0);
        assert!(!at(duration(true)).done);
        assert!(at(duration(true)).travel < 1.0);
        assert_eq!(at(duration(true) + 100.0), Clock::END);
        // And a size already there waits for the fade.
        assert!(!clock(100.0, duration(true), true).done);
    }
    #[test]
    fn only_a_mostly_revealed_dock_morphs() {
        assert!(!can_morph(false, 0.0));
        assert!(!can_morph(true, 1.0));
        assert!(!can_morph(true, 0.5));
        assert!(can_morph(true, 0.4));
        assert!(can_morph(true, 0.0));
    }
    #[test]
    fn the_dock_comes_back_over_many_frames() {
        // At 60 Hz, the coarsest usual screen.
        let frames = (0..=20)
            .map(|frame| 1.0 - clock(frame as f32 * 16.7, frame as f32 * 16.7, false).fade)
            .filter(|&expanded| (0.01..0.99).contains(&fades(expanded).0))
            .count();
        assert!(frames >= 6, "{frames}");
        assert_eq!(row_scale(900.0, 900.0), 1.0);
    }
    #[test]
    fn contents_overlap_only_while_both_are_faint() {
        for i in 0..=100 {
            let (dock, launcher) = fades(i as f32 / 100.0);
            assert!(dock.min(launcher) < 0.1, "{dock} {launcher}");
        }
    }
    #[test]
    fn drawing_and_pointer_offsets_agree() {
        for dpi in [96., 120.] {
            let scale = dpi / 96.;
            let (x, y) = content_offset(500. * scale, 200. * scale, 680. * scale, 487. * scale);
            assert_eq!((x, y), (-90. * scale, -287. * scale));
        }
    }

    #[test]
    fn side_content_stays_on_the_dock_edge() {
        let (x, y) = content_offset_on(Edge::Left, 680., 500., 680., 500.);
        assert_eq!((x, y), (0., 0.));
        let (x, y) = content_offset_on(Edge::Right, 680., 500., 680., 500.);
        assert_eq!((x, y), (0., 0.));
        // Mid-morph, before the launcher has grown to its full width.
        let (x, y) = content_offset_on(Edge::Left, 56., 500., 680., 500.);
        assert_eq!((x, y), (0., 0.));
        let (x, y) = content_offset_on(Edge::Right, 56., 500., 680., 500.);
        assert_eq!((x, y), (-624., 0.));
        let (x, y) = content_offset_on(Edge::Right, 680., 460., 680., 500.);
        assert_eq!((x, y), (0., -20.));
    }
}

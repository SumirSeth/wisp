//! Physical-pixel geometry and timing for the shared dock/launcher surface.
use windows::Win32::Foundation::RECT;

use crate::dock::logic::Edge;

/// How long the dock and launcher contents take to fade past each other and
/// the window to travel. The size runs a little longer than the fade on a steep
/// ease-out: most of the way at once, then a soft landing. Its last frames
/// move less than a pixel, so they cost no resize and, once the fade is
/// done, no drawing either.
fn timings(opening: bool) -> (std::time::Duration, std::time::Duration) {
    use crate::motion::{BASE, TRAVEL};
    (BASE, if opening { TRAVEL } else { BASE })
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
    timings(opening).1.as_secs_f32() * 1000.0
}

/// `faded_ms` after the cross-fade began and `travelled_ms` after the window
/// set out. The two differ once the launcher's height changes along the way.
pub fn clock(faded_ms: f32, travelled_ms: f32, opening: bool) -> Clock {
    use crate::motion::Curve;
    let (fade, travel) = timings(opening);
    let fade_t = faded_ms / (fade.as_secs_f32() * 1000.0);
    let travel_t = travelled_ms / (travel.as_secs_f32() * 1000.0);
    Clock {
        // One set of contents goes, then the other comes, within this one
        // fade. It eases out gently: on a steeper curve the dock's part would
        // pass in a frame or two, a blink. The first to go gets a third of
        // the time, and the one to stay the rest, landing softly.
        fade: 1.0 - (1.0 - fade_t.clamp(0.0, 1.0)).powi(2),
        // The window always lands, both ways, on the settling curve.
        travel: Curve::Enter.ease(travel_t),
        done: travel_t >= 1.0 && fade_t >= 1.0,
    }
}

/// The dock's and the launcher's opacity. Never both at once: text over text
/// reads as noise.
pub fn fades(expanded: f32) -> (f32, f32) {
    (
        (1.0 - expanded / 0.45).clamp(0.0, 1.0),
        ((expanded - 0.45) / 0.55).clamp(0.0, 1.0),
    )
}

/// How far, in DIPs, the dock's row sits towards its edge at `opacity`.
pub fn sunk(opacity: f32) -> f32 {
    8.0 * (1.0 - opacity).powi(2)
}

pub fn can_morph(visible: bool, hidden_fraction: f32) -> bool {
    visible && hidden_fraction <= 0.4
}

/// The window `travel` of the way from `from` to `to`, kept centred and on
/// the same bottom edge.
pub fn bounds(from: RECT, to: RECT, travel: f32) -> RECT {
    let mix = |a: i32, b: i32| a as f32 + (b - a) as f32 * travel.clamp(0.0, 1.0);
    let width = mix(from.right - from.left, to.right - to.left).round() as i32;
    let height = mix(from.bottom - from.top, to.bottom - to.top).round() as i32;
    let centre = mix(from.left + from.right, to.left + to.right) / 2.0;
    let left = (centre - width as f32 / 2.0).round() as i32;
    let bottom = mix(from.bottom, to.bottom).round() as i32;
    RECT {
        left,
        top: bottom - height,
        right: left + width,
        bottom,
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
    fn the_fade_is_over_by_the_time_the_size_lands() {
        for opening in [true, false] {
            let fade_ms = timings(opening).0.as_secs_f32() * 1000.0;
            let at_fade = clock(fade_ms, fade_ms, opening);
            assert_eq!(at_fade.fade, 1.0);
            assert!(fade_ms <= duration(opening));
            let mut last = 0.0;
            for ms in 0..=(duration(opening) as u32 + 50) {
                let c = clock(ms as f32, ms as f32, opening);
                assert!(c.travel >= last && c.travel <= 1.0);
                last = c.travel;
            }
            assert_eq!(clock(duration(opening), duration(opening), opening), Clock::END);
        }
        // A closing morph is the shorter one.
        assert!(duration(false) < duration(true));
    }
    #[test]
    fn a_morph_is_over_once_both_the_fade_and_the_size_are() {
        // The height changed 100 ms in: the fade ends on time, the size later.
        let at = |ms: f32| clock(ms, ms - 100.0, true);
        assert_eq!(at(timings(true).0.as_secs_f32() * 1000.0).fade, 1.0);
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
        assert!(frames >= 5, "{frames}");
        assert_eq!(sunk(1.0), 0.0);
    }
    #[test]
    fn contents_never_overlap() {
        for i in 0..=100 {
            let (dock, launcher) = fades(i as f32 / 100.0);
            assert!(dock == 0.0 || launcher == 0.0);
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

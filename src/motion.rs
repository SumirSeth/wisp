//! One motion vocabulary for the whole app: four lengths, two curves, and a
//! small tween that every transition is sampled from.

use std::time::{Duration, Instant};

/// A short response: opacity, hover, a mirror.
pub const QUICK: Duration = Duration::from_millis(90);
/// The default: a popup, an item leaving.
pub const BASE: Duration = Duration::from_millis(160);
/// A journey: the launcher opening, dock items moving to their place.
pub const TRAVEL: Duration = Duration::from_millis(200);
/// Coming to rest: the launcher turning back into the dock. Nothing waits
/// for it, as the previous app has the focus from the start.
pub const SETTLE: Duration = Duration::from_millis(220);

/// Eased progress for something appearing or moving to its destination.
pub fn enter(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(5)
}

/// Eased progress for something disappearing. Only for exits.
pub fn exit(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t
}

/// Where something is `t` of the way through a move, `eased` along its curve,
/// when it already had a `speed` as the move began. The curve leaves at
/// `slope` times its mean speed; both speeds are per whole move.
///
/// Something at rest keeps to the curve. The faster it was, the closer it
/// leaves at its own speed instead, which is gone by the end.
pub fn carried(from: f32, to: f32, (t, eased, slope): (f32, f32, f32), speed: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let distance = to - from;
    let own = slope * distance;
    let share = if speed == 0.0 {
        0.0
    } else {
        (speed.abs() / own.abs().max(f32::EPSILON)).min(1.0)
    };
    from + distance * eased + (speed - share * own) * t * (1.0 - t).powi(5)
}

/// Which end of the standard a transition is heading for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    Enter,
    Exit,
}

impl Curve {
    pub fn ease(self, t: f32) -> f32 {
        match self {
            Self::Enter => enter(t),
            Self::Exit => exit(t),
        }
    }

    /// The curve for a move towards `to` from `from`.
    pub fn towards(from: f32, to: f32) -> Self {
        if to >= from { Self::Enter } else { Self::Exit }
    }
}

/// Milliseconds since `start`, stretched by `WISP_CAPTURE_SLOWDOWN`.
pub fn elapsed_ms(start: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(start).as_secs_f32() * 1000.0 / crate::util::perf::slowdown()
}

/// The same stretch as a duration, for animations that keep their own clock.
pub fn since(start: Instant, now: Instant) -> Duration {
    Duration::from_secs_f32(elapsed_ms(start, now) / 1000.0)
}

/// Whether motion should be skipped: Windows' setting or a capture override.
pub fn reduced() -> bool {
    !crate::theme::animations_enabled() || crate::util::perf::hook_on("WISP_REDUCED_MOTION")
}

/// A scalar transition over one clock.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    start: Instant,
    from: f32,
    to: f32,
    duration: Duration,
    curve: Curve,
}

impl Tween {
    pub fn new(now: Instant, from: f32, to: f32, duration: Duration, curve: Curve) -> Self {
        Self {
            start: now,
            from,
            to,
            duration,
            curve,
        }
    }

    /// A tween that has nothing to do.
    pub fn settled(now: Instant, value: f32) -> Self {
        Self::new(now, value, value, Duration::ZERO, Curve::Enter)
    }

    /// A settled tween for a value, for fields built long before a clock.
    pub fn rest(value: f32) -> Self {
        Self::settled(Instant::now(), value)
    }

    fn progress(&self, now: Instant) -> f32 {
        let duration = self.duration.as_secs_f32() * 1000.0;
        if duration <= 0.0 {
            return 1.0;
        }
        (elapsed_ms(self.start, now) / duration).clamp(0.0, 1.0)
    }

    pub fn value(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * self.curve.ease(self.progress(now))
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// Both ends of the current segment.
    pub fn span(&self) -> (f32, f32) {
        (self.from, self.to)
    }

    pub fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }

    /// Starts a new segment from the value showing now, never from the old
    /// target: an interrupted transition continues where it was.
    pub fn retarget(&mut self, now: Instant, to: f32, duration: Duration, curve: Curve) {
        *self = Self::new(now, self.value(now), to, duration, curve);
    }

    /// The same clock and curve over a different span.
    pub fn retimed(&self, from: f32, to: f32) -> Self {
        Self { from, to, ..*self }
    }

    /// Ends the current segment at its target.
    pub fn snap(&mut self) {
        self.from = self.to;
        self.duration = Duration::ZERO;
    }

    /// Jumps to `value`, running or not.
    pub fn jump(&mut self, value: f32) {
        *self = Self::settled(self.start, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_start_and_end_flat_and_never_overshoot() {
        for curve in [Curve::Enter, Curve::Exit] {
            assert_eq!(curve.ease(0.0), 0.0);
            assert_eq!(curve.ease(1.0), 1.0);
            assert_eq!(curve.ease(-0.5), 0.0);
            assert_eq!(curve.ease(1.5), 1.0);
            let mut last = 0.0;
            for i in 0..=100 {
                let value = curve.ease(i as f32 / 100.0);
                assert!((0.0..=1.0).contains(&value));
                assert!(value >= last);
                last = value;
            }
        }
    }

    #[test]
    fn an_exit_is_further_along_than_an_enter_at_the_same_time() {
        // Under the same duration, a disappearing thing is smaller, and so
        // gets out of the way sooner, than an appearing one.
        for i in 1..100 {
            let t = i as f32 / 100.0;
            assert!(exit(t) < enter(t), "{t}");
        }
    }

    #[test]
    fn a_tween_hits_both_ends_and_is_monotonic() {
        let start = Instant::now();
        let tween = Tween::new(start, 2.0, 8.0, BASE, Curve::Enter);
        assert_eq!(tween.value(start), 2.0);
        assert_eq!(tween.value(start + BASE), 8.0);
        assert!(!tween.done(start));
        assert!(tween.done(start + BASE));
        let mut last = f32::MIN;
        for ms in 0..=200 {
            let value = tween.value(start + Duration::from_millis(ms));
            assert!(value >= last);
            last = value;
        }
    }

    #[test]
    fn retargeting_continues_from_the_displayed_value() {
        let start = Instant::now();
        let mut tween = Tween::new(start, 0.0, 1.0, TRAVEL, Curve::Enter);
        let middle = start + TRAVEL / 2;
        let shown = tween.value(middle);
        tween.retarget(middle, 0.0, QUICK, Curve::Exit);
        assert_eq!(tween.value(middle), shown);
        assert_eq!(tween.value(middle + QUICK), 0.0);
    }

    #[test]
    fn a_snap_finishes_without_frames() {
        let start = Instant::now();
        let mut tween = Tween::new(start, 0.0, 1.0, TRAVEL, Curve::Enter);
        tween.snap();
        assert_eq!(tween.value(start), 1.0);
        assert!(tween.done(start));
    }

    #[test]
    fn a_settled_tween_never_animates() {
        let now = Instant::now();
        let tween = Tween::settled(now, 0.5);
        assert_eq!(tween.value(now), 0.5);
        assert!(tween.done(now));
    }
}

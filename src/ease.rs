//! The curves Wisp's animations follow. Each takes progress from 0 to 1 and
//! stays within 0 and 1, except `out_back`, which passes 1 and settles back.

/// Fast at first, then settling.
pub fn out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Most of the way at once, then a long soft landing: the launcher's morph.
pub fn out_quint(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(5)
}

/// Slow at first, then quick: things leaving.
pub fn in_quad(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t
}

/// Quick at first, then a long soft landing that stops exactly at the
/// end: the dock sliding in.
pub fn out_quart(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

/// Quick, a little past the end, then back: the notification flyout's zoom.
/// `overshoot` 1 goes about 4% past; 1.7 about 10%.
pub fn out_back(t: f32, overshoot: f32) -> f32 {
    let u = t.clamp(0.0, 1.0) - 1.0;
    1.0 + (overshoot + 1.0) * u * u * u + overshoot * u * u
}

/// Gentle at both ends: the dock's slide and the lift of a hovered icon.
pub fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_start_at_zero_end_at_one_and_never_overshoot() {
        for curve in [out_cubic, out_quart, out_quint, in_quad, smoothstep] {
            assert_eq!(curve(0.0), 0.0);
            assert_eq!(curve(1.0), 1.0);
            assert_eq!(curve(-0.5), 0.0);
            assert_eq!(curve(1.5), 1.0);
            let mut last = 0.0;
            for i in 0..=100 {
                let value = curve(i as f32 / 100.0);
                assert!((0.0..=1.0).contains(&value));
                assert!(value >= last);
                last = value;
            }
        }
    }

    #[test]
    fn curves_keep_their_shapes() {
        // The morph covers most of its way early; the slide is even about its middle.
        assert_eq!(out_cubic(0.5), 0.875);
        assert_eq!(smoothstep(0.5), 0.5);
        assert_eq!(smoothstep(0.25), 0.15625);
    }

    #[test]
    fn out_back_springs_past_the_end_and_settles() {
        assert_eq!(out_back(0.0, 1.0), 0.0);
        assert_eq!(out_back(1.0, 1.0), 1.0);
        assert_eq!(out_back(1.5, 1.0), 1.0);
        let peak = (0..=100).map(|i| out_back(i as f32 / 100.0, 1.0)).fold(0.0, f32::max);
        assert!(peak > 1.03 && peak < 1.04, "{peak}");
    }
}

//! Short, interruptible collection-item transitions.

use std::time::{Duration, Instant};

pub const ENTER_MS: u64 = 220;
pub const MOVE_MS: u64 = 240;
/// Shorter than an entry: a leaving item should get out of the way.
pub const EXIT_MS: u64 = 160;
/// How long the notification flyout takes to settle when it opens.
pub const FLYOUT_SETTLE_MS: u64 = 240;
/// How small a new item starts. Enough to read as growing in, not popping.
const ENTER_SCALE: f32 = 0.6;

/// The flyout's zoom as it opens: it starts small, settles just past full
/// size, then rests at 1.
pub fn flyout_settle(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    0.82 + 0.18 * crate::ease::out_back(t, 1.1)
}

pub fn zoom(opacity: f32) -> f32 {
    ENTER_SCALE + (1.0 - ENTER_SCALE) * opacity.clamp(0.0, 1.0)
}

/// Samples an app's horizontal position and opacity in the dock row.
pub(super) fn app_slot(
    row: super::logic::RowLayout,
    slot: usize,
    scroll: usize,
    scale: f32,
    transition: Option<&Motion>,
    now: Instant,
) -> (f32, f32) {
    let left = row.left(slot, scale);
    transition.map_or((left, 1.0), |transition| {
        let (position, opacity, _) = transition.value(now);
        let destination = (slot - 1 + scroll) as f32;
        // Bottom keeps main's arithmetic, so its rounding and hit edges match.
        let offset = if row.apps.edge.vertical() {
            (position - destination) * row.apps.step(scale)
        } else {
            (position - destination) * super::logic::SLOT * scale
        };
        (left + offset, opacity)
    })
}

pub(super) fn inline_slot(
    left: f32,
    index: usize,
    scale: f32,
    step: f32,
    transition: Option<Motion>,
    now: Instant,
) -> (f32, f32) {
    transition.map_or((left, 1.0), |transition| {
        let (position, opacity, _) = transition.value(now);
        (left + (position - index as f32) * step * scale, opacity)
    })
}

pub(super) struct FlyoutGeometry {
    width: f32,
    height: f32,
    columns: usize,
    pub zoom: f32,
}

impl FlyoutGeometry {
    pub fn new((width, height): (f32, f32), columns: usize, opening: Option<Instant>, now: Instant) -> Self {
        let zoom = opening.map_or(1.0, |started| {
            flyout_settle(now.duration_since(started).as_secs_f32() * 1000.0 / FLYOUT_SETTLE_MS as f32)
        });
        Self {
            width,
            height,
            columns,
            zoom,
        }
    }

    /// Samples one cell's drawn and interactive bounds, in DIPs.
    pub fn cell(&self, index: usize, transition: Option<&super::TrayMotion>, now: Instant) -> ([f32; 4], f32) {
        let (x, y, opacity) = transition
            .and_then(|transition| {
                let (x, y) = transition.cell?;
                Some((x.value(now).0, y.value(now).0, transition.fade.value(now).1))
            })
            .unwrap_or_else(|| {
                let (x, y) = super::logic::flyout_cell_with_columns(index, self.columns);
                (x, y, 1.0)
            });
        let left = self.width / 2.0 + (x - self.width / 2.0) * self.zoom;
        let top = self.height / 2.0 + (y - self.height / 2.0) * self.zoom;
        let size = super::logic::FLYOUT_CELL * self.zoom;
        ([left, top, left + size, top + size], opacity)
    }
}

pub(super) fn contains([left, top, right, bottom]: [f32; 4], x: f32, y: f32) -> bool {
    (left..right).contains(&x) && (top..bottom).contains(&y)
}

#[derive(Debug, Clone, Copy)]
pub struct Motion {
    pub from: f32,
    pub to: f32,
    pub opacity_from: f32,
    pub opacity_to: f32,
    pub started: Instant,
    pub duration: Duration,
    /// Leaving items speed up as they go; everything else settles.
    pub accelerate: bool,
}

impl Motion {
    /// An item travelling towards its place, fading in as it goes.
    pub fn arriving(from: f32, to: f32, opacity_from: f32, duration: Duration, now: Instant) -> Self {
        Self {
            from,
            to,
            opacity_from,
            opacity_to: 1.0,
            started: now,
            duration,
            accelerate: false,
        }
    }

    /// An item that leaves where it stands, fading out without sliding.
    pub fn departing(position: f32, opacity_from: f32, duration: Duration, now: Instant) -> Self {
        Self {
            from: position,
            to: position,
            opacity_from,
            opacity_to: 0.0,
            started: now,
            duration,
            accelerate: true,
        }
    }

    pub fn progress(self, now: Instant) -> (f32, bool) {
        let t = (now.duration_since(self.started).as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let eased = if self.accelerate {
            crate::ease::in_quad(t)
        } else {
            crate::ease::out_cubic(t)
        };
        (eased, t < 1.0)
    }

    pub fn value(self, now: Instant) -> (f32, f32, bool) {
        let (eased, active) = self.progress(now);
        (
            self.from + (self.to - self.from) * eased,
            self.opacity_from + (self.opacity_to - self.opacity_from) * eased,
            active,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flyout_hits_use_zoomed_cell_edges() {
        let start = Instant::now();
        let (opening, _) = FlyoutGeometry::new(
            super::super::logic::flyout_size(5),
            super::super::logic::FLYOUT_COLUMNS,
            Some(start),
            start,
        )
        .cell(0, None, start);
        let (rest, _) = FlyoutGeometry::new(
            super::super::logic::flyout_size(5),
            super::super::logic::FLYOUT_COLUMNS,
            None,
            start,
        )
        .cell(0, None, start);
        assert!(contains(rest, rest[0], rest[1]));
        assert!(!contains(opening, rest[0], rest[1]));
        assert!(contains(opening, opening[0], opening[1]));
        assert!(!contains(opening, opening[2], opening[1]));
    }

    #[test]
    fn transition_reaches_both_identity_position_and_opacity_endpoints() {
        let start = Instant::now();
        let motion = Motion {
            from: 3.0,
            to: 1.0,
            opacity_from: 0.0,
            opacity_to: 1.0,
            started: start,
            duration: Duration::from_millis(MOVE_MS),
            accelerate: false,
        };
        assert_eq!(motion.value(start), (3.0, 0.0, true));
        assert_eq!(motion.value(start + Duration::from_millis(MOVE_MS)), (1.0, 1.0, false));
    }

    #[test]
    fn transition_midpoint_eases_toward_target_without_overshoot() {
        let start = Instant::now();
        let motion = Motion {
            from: 0.0,
            to: 2.0,
            opacity_from: 1.0,
            opacity_to: 0.0,
            started: start,
            duration: Duration::from_millis(MOVE_MS),
            accelerate: false,
        };
        let (position, opacity, active) = motion.value(start + Duration::from_millis(MOVE_MS / 2));
        assert!(position > 1.0 && position < 2.0);
        assert!(opacity < 0.5 && opacity > 0.0);
        assert!(active);
    }

    #[test]
    fn flyout_settle_overshoots_then_rests_at_full_size() {
        assert!(flyout_settle(0.0) < 1.0);
        assert!(flyout_settle(0.65) > 1.0);
        assert_eq!(flyout_settle(1.0), 1.0);
    }

    #[test]
    fn zoom_follows_opacity_and_returns_to_full_size() {
        assert_eq!(zoom(0.0), ENTER_SCALE);
        assert!(zoom(0.5) > ENTER_SCALE && zoom(0.5) < 1.0);
        assert_eq!(zoom(1.0), 1.0);
    }
}

//! Short, interruptible collection-item transitions.

use std::time::{Duration, Instant};

/// How long a press on a reorderable dock item waits before it lifts.
pub const REORDER_HOLD: Duration = Duration::from_millis(500);

/// How small a new item starts. Enough to read as growing in, not popping.
const ENTER_SCALE: f32 = 0.6;

/// Whether a drag that has started lifts its item: a swipeable card only once
/// the hold has made it a reorder, anything else as soon as it moves.
pub fn lifts_on_drag(swipeable: bool, held: bool) -> bool {
    !swipeable || held
}

/// The wait left before a press held for `held` may lift. Win32 timers can fire
/// a tick early, so a hold timer asks again rather than dropping the lift.
pub fn hold_left(held: Duration) -> Option<Duration> {
    (held < REORDER_HOLD).then(|| REORDER_HOLD - held)
}

pub fn zoom(opacity: f32) -> f32 {
    ENTER_SCALE + (1.0 - ENTER_SCALE) * opacity.clamp(0.0, 1.0)
}

/// Samples an app's along-axis position and opacity in the dock row.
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
        let offset = (position - destination) * row.apps.step(scale);
        (left + offset, opacity)
    })
}

pub(super) fn inline_slot(
    left: f32,
    index: usize,
    edge: super::logic::Edge,
    scale: f32,
    transition: Option<Motion>,
    now: Instant,
) -> (f32, f32) {
    transition.map_or((left, 1.0), |transition| {
        let (position, opacity, _) = transition.value(now);
        let width = super::logic::Part::Tray(index).width(edge);
        (left + (position - index as f32) * width * scale, opacity)
    })
}

pub(super) const LIST_ROW: f32 = 33.0;
const LIST_ICON_CELL: f32 = 40.0;
const LIST_LABEL_START: f32 = 48.0;
const LIST_LABEL_END: f32 = 12.0;

#[derive(Clone, Copy)]
pub(super) enum FlyoutLayout {
    Grid { columns: usize },
    List { scroll: f32 },
}

impl FlyoutLayout {
    pub fn origin(self, index: usize) -> (f32, f32) {
        match self {
            Self::Grid { columns } => super::logic::flyout_cell_with_columns(index, columns),
            Self::List { .. } => (0.0, index as f32 * LIST_ROW),
        }
    }
}

pub(super) fn list_size(
    count: usize,
    label_width: f32,
    available: f32,
    work_height: f32,
    max_width: Option<u16>,
) -> (f32, f32) {
    if count == 0 {
        return (0.0, 0.0);
    }
    let width = (LIST_LABEL_START + label_width + LIST_LABEL_END)
        .min(available.max(0.0))
        .min(max_width.map_or(f32::INFINITY, f32::from));
    let height = (count as f32 * LIST_ROW).min((work_height - 80.0).max(120.0));
    (width, height)
}

pub(super) struct FlyoutGeometry {
    size: (f32, f32),
    layout: FlyoutLayout,
}

pub(super) struct FlyoutCell {
    pub row: [f32; 4],
    pub icon: [f32; 4],
    pub label: Option<[f32; 4]>,
    pub opacity: f32,
}

impl FlyoutGeometry {
    pub fn new(size: (f32, f32), layout: FlyoutLayout) -> Self {
        Self { size, layout }
    }

    pub fn is_list(&self) -> bool {
        matches!(self.layout, FlyoutLayout::List { .. })
    }

    pub fn viewport(&self) -> [f32; 4] {
        [0.0, 0.0, self.size.0, self.size.1]
    }

    /// The same sampled bounds drive hit tests, pixels, and app callbacks.
    pub fn cell(&self, index: usize, transition: Option<&super::TrayMotion>, now: Instant) -> FlyoutCell {
        let (x, y, opacity) = transition
            .and_then(|transition| {
                let (x, y) = transition.cell?;
                Some((x.value(now).0, y.value(now).0, transition.fade.value(now).1))
            })
            .unwrap_or_else(|| {
                let (x, y) = self.layout.origin(index);
                (x, y, 1.0)
            });
        let width = self.size.0;
        let left = x;
        let top = |scroll| y - scroll;
        match self.layout {
            FlyoutLayout::Grid { .. } => {
                let top = top(0.0);
                let size = super::logic::FLYOUT_CELL;
                let row = [left, top, left + size, top + size];
                FlyoutCell {
                    row,
                    icon: row,
                    label: None,
                    opacity,
                }
            }
            FlyoutLayout::List { scroll } => {
                let top = top(scroll);
                let bottom = top + LIST_ROW;
                let right = left + width;
                let label_left = left + LIST_LABEL_START;
                let label_right = right - LIST_LABEL_END;
                FlyoutCell {
                    row: [left, top, right, bottom],
                    icon: [left, top, left + LIST_ICON_CELL, bottom],
                    label: (label_right > label_left).then_some([label_left, top, label_right, bottom]),
                    opacity,
                }
            }
        }
    }

    /// Hidden list rows use the existing chevron fallback. Partly visible
    /// rows publish only what the flyout shows.
    pub fn published_icon(&self, cell: &FlyoutCell) -> Option<[f32; 4]> {
        if !self.is_list() {
            return Some(cell.icon);
        }
        let [left, top, right, bottom] = cell.icon;
        let rect = [
            left.max(0.0),
            top.max(0.0),
            right.min(self.size.0),
            bottom.min(self.size.1),
        ];
        (rect[0] < rect[2] && rect[1] < rect[3]).then_some(rect)
    }

    pub fn hits(&self, cell: &FlyoutCell, x: f32, y: f32) -> bool {
        cell.opacity > 0.0 && (!self.is_list() || contains(self.viewport(), x, y)) && contains(cell.row, x, y)
    }
}

pub(super) fn contains([left, top, right, bottom]: [f32; 4], x: f32, y: f32) -> bool {
    (left..right).contains(&x) && (top..bottom).contains(&y)
}

#[derive(Debug, Clone, Copy)]
pub struct Motion {
    position: crate::motion::Tween,
    opacity: crate::motion::Tween,
}

impl Motion {
    /// An item travelling towards its place, fading in as it goes.
    pub fn arriving(from: f32, to: f32, opacity_from: f32, now: Instant) -> Self {
        use crate::motion::{Curve, TRAVEL};
        Self {
            position: crate::motion::Tween::new(now, from, to, TRAVEL, Curve::Enter),
            opacity: crate::motion::Tween::new(now, opacity_from, 1.0, TRAVEL, Curve::Enter),
        }
    }

    /// An item that leaves where it stands, fading out without sliding.
    pub fn departing(position: f32, opacity_from: f32, now: Instant) -> Self {
        // The curve its place closes on, so neighbours don't slide over it.
        use crate::motion::{Curve, TRAVEL};
        Self {
            position: crate::motion::Tween::new(now, position, position, TRAVEL, Curve::Enter),
            opacity: crate::motion::Tween::new(now, opacity_from, 0.0, TRAVEL, Curve::Enter),
        }
    }

    /// One axis of a fade, on the same clock and curve.
    pub fn axis(self, from: f32, to: f32) -> Self {
        Self {
            position: self.opacity.retimed(from, to),
            opacity: self.opacity,
        }
    }

    /// Both ends of the position segment.
    pub fn span(self) -> (f32, f32) {
        self.position.span()
    }

    pub fn value(self, now: Instant) -> (f32, f32, bool) {
        (
            self.position.value(now),
            self.opacity.value(now),
            !self.opacity.done(now),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flyout_hits_use_the_laid_out_cell_edges() {
        let now = Instant::now();
        let geometry = FlyoutGeometry::new(
            super::super::logic::flyout_size(5),
            FlyoutLayout::Grid {
                columns: super::super::logic::FLYOUT_COLUMNS,
            },
        );
        let cell = geometry.cell(0, None, now).row;
        assert!(contains(cell, cell[0], cell[1]));
        assert!(!contains(cell, cell[2], cell[1]));
        assert!(!contains(cell, cell[0], cell[3]));
    }

    #[test]
    fn list_geometry_shares_scrolled_rows_between_hits_and_published_icons() {
        let now = Instant::now();
        let size = list_size(10, 180.0, 400.0, 180.0, None);
        assert_eq!(size, (240.0, 120.0));
        let geometry = FlyoutGeometry::new(size, FlyoutLayout::List { scroll: 40.0 });
        let hidden = geometry.cell(0, None, now);
        assert_eq!(geometry.published_icon(&hidden), None);
        assert!(!geometry.hits(&hidden, 20.0, 1.0));
        let row = geometry.cell(1, None, now);
        assert_eq!(row.row, [0.0, -7.0, 240.0, 26.0]);
        assert_eq!(row.label, Some([48.0, -7.0, 228.0, 26.0]));
        assert_eq!(geometry.published_icon(&row), Some([0.0, 0.0, 40.0, 26.0]));
        assert!(geometry.hits(&row, 150.0, 25.0));
        assert!(!geometry.hits(&row, 150.0, 26.0));
        let last = geometry.cell(4, None, now);
        assert_eq!(geometry.published_icon(&last), Some([0.0, 92.0, 40.0, 120.0]));
        assert!(!geometry.hits(&last, 15.0, 120.0));
    }

    #[test]
    fn width_fits_single_long_label_and_clamps_to_available_space() {
        assert_eq!(list_size(1, 180.0, 500.0, 900.0, None), (240.0, 33.0));
        assert_eq!(list_size(1, 180.0, 190.0, 900.0, None), (190.0, 33.0));
        assert_eq!(list_size(40, 100.0, 500.0, 900.0, None), (160.0, 820.0));
        assert_eq!(list_size(1, 180.0, 500.0, 900.0, Some(160)), (160.0, 33.0));
        assert_eq!(list_size(1, 180.0, 150.0, 900.0, Some(160)), (150.0, 33.0));
        assert_eq!(list_size(0, 180.0, 190.0, 900.0, None), (0.0, 0.0));
    }

    #[test]
    fn list_geometry_keeps_icon_and_label_on_the_same_row() {
        let now = Instant::now();
        let geometry = FlyoutGeometry::new((240.0, 99.0), FlyoutLayout::List { scroll: 0.0 });
        let cell = geometry.cell(0, None, now);
        let [left, top, _, bottom] = cell.row;
        let label = cell.label.unwrap();
        assert_eq!(label[0], left + 48.0);
        assert_eq!([label[1], label[3]], [top, bottom]);
        assert!(geometry.hits(&cell, 1.0, top));
        assert!(geometry.hits(&cell, label[0], top));
        assert!(!geometry.hits(&cell, cell.row[2], top));
        assert_eq!(geometry.published_icon(&cell), Some(cell.icon));
    }

    #[test]
    fn grid_keeps_cell_and_callback_rect_identical() {
        let now = Instant::now();
        let layout = FlyoutLayout::Grid { columns: 5 };
        let geometry = FlyoutGeometry::new((216.0, 96.0), layout);
        let cell = geometry.cell(6, None, now);
        assert_eq!(cell.row, [48.0, 48.0, 88.0, 88.0]);
        assert_eq!(cell.label, None);
        assert_eq!(geometry.published_icon(&cell), Some(cell.row));
        assert!(geometry.hits(&cell, 87.0, 87.0));
        assert!(!geometry.hits(&cell, 88.0, 87.0));
    }

    #[test]
    fn an_arrival_reaches_its_position_and_opacity() {
        let start = Instant::now();
        let motion = Motion::arriving(3.0, 1.0, 0.0, start);
        assert_eq!(motion.value(start), (3.0, 0.0, true));
        assert_eq!(motion.value(start + crate::motion::TRAVEL), (1.0, 1.0, false));
        let (position, opacity, active) = motion.value(start + crate::motion::TRAVEL / 2);
        assert!(position > 1.0 && position < 3.0);
        assert!(opacity > 0.0 && opacity < 1.0);
        assert!(active);
    }

    #[test]
    fn a_departure_fades_as_neighbours_close_in() {
        let start = Instant::now();
        let leaving = Motion::departing(2.0, 1.0, start);
        let arriving = Motion::arriving(0.0, 2.0, 0.0, start);
        for ms in (0..=200).step_by(20) {
            let now = start + Duration::from_millis(ms);
            let (position, opacity, _) = leaving.value(now);
            assert_eq!(position, 2.0);
            assert!((opacity - (1.0 - arriving.value(now).1)).abs() < 1e-4);
        }
    }

    #[test]
    fn zoom_follows_opacity_and_returns_to_full_size() {
        assert_eq!(zoom(0.0), ENTER_SCALE);
        assert!(zoom(0.5) > ENTER_SCALE && zoom(0.5) < 1.0);
        assert_eq!(zoom(1.0), 1.0);
    }

    #[test]
    fn a_swipeable_card_lifts_only_after_the_hold() {
        assert!(lifts_on_drag(false, false));
        assert!(lifts_on_drag(false, true));
        assert!(!lifts_on_drag(true, false));
        assert!(lifts_on_drag(true, true));
    }

    #[test]
    fn an_early_hold_timer_waits_out_the_rest() {
        assert_eq!(hold_left(Duration::ZERO), Some(REORDER_HOLD));
        assert_eq!(
            hold_left(REORDER_HOLD - Duration::from_millis(15)),
            Some(Duration::from_millis(15))
        );
        assert_eq!(hold_left(REORDER_HOLD), None);
        assert_eq!(hold_left(REORDER_HOLD + Duration::from_millis(1)), None);
    }
}

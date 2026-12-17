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
    pub zoom: f32,
}

pub(super) struct FlyoutCell {
    pub row: [f32; 4],
    pub icon: [f32; 4],
    pub label: Option<[f32; 4]>,
    pub opacity: f32,
}

impl FlyoutGeometry {
    pub fn new(size: (f32, f32), layout: FlyoutLayout, opening: Option<Instant>, now: Instant) -> Self {
        let zoom = opening.map_or(1.0, |started| {
            flyout_settle(now.saturating_duration_since(started).as_secs_f32() * 1000.0 / FLYOUT_SETTLE_MS as f32)
        });
        Self { size, layout, zoom }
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
        let (width, height) = self.size;
        let left = width / 2.0 + (x - width / 2.0) * self.zoom;
        let top = |scroll| height / 2.0 + (y - scroll - height / 2.0) * self.zoom;
        match self.layout {
            FlyoutLayout::Grid { .. } => {
                let top = top(0.0);
                let size = super::logic::FLYOUT_CELL * self.zoom;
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
                let bottom = top + LIST_ROW * self.zoom;
                let right = left + width * self.zoom;
                let label_left = left + LIST_LABEL_START * self.zoom;
                let label_right = right - LIST_LABEL_END * self.zoom;
                FlyoutCell {
                    row: [left, top, right, bottom],
                    icon: [left, top, left + LIST_ICON_CELL * self.zoom, bottom],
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
        let opening = FlyoutGeometry::new(
            super::super::logic::flyout_size(5),
            FlyoutLayout::Grid {
                columns: super::super::logic::FLYOUT_COLUMNS,
            },
            Some(start),
            start,
        )
        .cell(0, None, start)
        .row;
        let rest = FlyoutGeometry::new(
            super::super::logic::flyout_size(5),
            FlyoutLayout::Grid {
                columns: super::super::logic::FLYOUT_COLUMNS,
            },
            None,
            start,
        )
        .cell(0, None, start)
        .row;
        assert!(contains(rest, rest[0], rest[1]));
        assert!(!contains(opening, rest[0], rest[1]));
        assert!(contains(opening, opening[0], opening[1]));
        assert!(!contains(opening, opening[2], opening[1]));
    }

    #[test]
    fn list_geometry_shares_scrolled_rows_between_hits_and_published_icons() {
        let now = Instant::now();
        let size = list_size(10, 180.0, 400.0, 180.0, None);
        assert_eq!(size, (240.0, 120.0));
        let geometry = FlyoutGeometry::new(size, FlyoutLayout::List { scroll: 40.0 }, None, now);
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
    fn list_opening_animates_icon_and_label_with_the_same_row() {
        let now = Instant::now();
        let geometry = FlyoutGeometry::new((240.0, 99.0), FlyoutLayout::List { scroll: 0.0 }, Some(now), now);
        let cell = geometry.cell(0, None, now);
        let [left, top, _, bottom] = cell.row;
        let label = cell.label.unwrap();
        assert!(left > 0.0 && top > 0.0);
        assert_eq!(label[0], left + 48.0 * geometry.zoom);
        assert_eq!([label[1], label[3]], [top, bottom]);
        assert!(!geometry.hits(&cell, 1.0, top));
        assert!(geometry.hits(&cell, label[0], top));
        assert_eq!(geometry.published_icon(&cell), Some(cell.icon));
    }

    #[test]
    fn grid_keeps_cell_and_callback_rect_identical() {
        let now = Instant::now();
        let layout = FlyoutLayout::Grid { columns: 5 };
        let geometry = FlyoutGeometry::new((216.0, 96.0), layout, None, now);
        let cell = geometry.cell(6, None, now);
        assert_eq!(cell.row, [48.0, 48.0, 88.0, 88.0]);
        assert_eq!(cell.label, None);
        assert_eq!(geometry.published_icon(&cell), Some(cell.row));
        assert!(geometry.hits(&cell, 87.0, 87.0));
        assert!(!geometry.hits(&cell, 88.0, 87.0));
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

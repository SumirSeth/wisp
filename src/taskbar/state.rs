//! State comparisons independent of Win32.

use std::time::{Duration, Instant};

use crate::dock::logic::Edge;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub const AUTOHIDE: u32 = 1;

pub fn hidden_state(previous: u32) -> u32 {
    previous | AUTOHIDE
}

/// Reclaim only a strip attributable to this taskbar; retain other appbars.
pub fn reclaimed_work(monitor: Rect, work: Rect, bar: Rect) -> Rect {
    let mut target = work;
    if bar.left <= monitor.left && bar.right >= monitor.right {
        if bar.top <= work.bottom && bar.bottom >= monitor.bottom && bar.top > monitor.top {
            target.bottom = monitor.bottom;
        } else if bar.bottom >= work.top && bar.top <= monitor.top && bar.bottom < monitor.bottom {
            target.top = monitor.top;
        }
    } else if bar.top <= monitor.top && bar.bottom >= monitor.bottom {
        if bar.left <= work.right && bar.right >= monitor.right && bar.left > monitor.left {
            target.right = monitor.right;
        } else if bar.right >= work.left && bar.left <= monitor.left && bar.right < monitor.right {
            target.left = monitor.left;
        }
    }
    target
}

/// Whether a work area leaves `edge` of its screen free, by a pixel or more.
pub fn edge_is_free(monitor: Rect, work: Rect, edge: Edge) -> bool {
    match edge {
        Edge::Bottom => work.bottom < monitor.bottom,
        Edge::Left => work.left > monitor.left,
        Edge::Right => work.right < monitor.right,
    }
}

/// The outermost pixel along `edge` of a screen.
pub fn edge_pixel(monitor: Rect, edge: Edge) -> Rect {
    match edge {
        Edge::Bottom => Rect {
            top: monitor.bottom - 1,
            ..monitor
        },
        Edge::Left => Rect {
            right: monitor.left + 1,
            ..monitor
        },
        Edge::Right => Rect {
            left: monitor.right - 1,
            ..monitor
        },
    }
}

/// Reclaiming the hidden taskbar's strip must not take the pixel an app bar
/// keeps on the same edge. Where the pixel is lost already, this leaves the
/// work area alone: [`Retry`] decides when to claim it again.
pub fn keep_edge_pixel(monitor: Rect, before: Rect, target: &mut Rect, edge: Edge) {
    if !edge_is_free(monitor, before, edge) {
        return;
    }
    let pixel = edge_pixel(monitor, edge);
    match edge {
        Edge::Bottom => target.bottom = target.bottom.min(pixel.top),
        Edge::Left => target.left = target.left.max(pixel.right),
        Edge::Right => target.right = target.right.min(pixel.left),
    }
}

/// When to claim a lost pixel again.
///
/// Every claim changes the work area, which reaches all open windows.
/// Answering each loss at once would never end where something keeps undoing
/// it, and slows the whole desktop down. So the wait doubles with each quick
/// loss, but the pixel is never given up for good.
#[derive(Clone, Copy, Debug)]
pub struct Retry {
    claimed: Instant,
    wait: Duration,
}

impl Retry {
    const FIRST: Duration = Duration::from_secs(2);
    const MOST: Duration = Duration::from_secs(600);

    pub fn new(now: Instant) -> Self {
        Self {
            claimed: now,
            wait: Self::FIRST,
        }
    }

    /// The pixel is gone. `None` to claim it now, otherwise how long to wait.
    pub fn lost(&mut self, now: Instant) -> Option<Duration> {
        let held = now.saturating_duration_since(self.claimed);
        if held < self.wait {
            return Some(self.wait - held);
        }
        self.wait = if held > self.wait * 2 {
            Self::FIRST
        } else {
            (self.wait * 2).min(Self::MOST)
        };
        self.claimed = now;
        None
    }
}

/// Limits how often a screen's work area is set directly, for the same reason
/// as [`Retry`]. A few changes in a row are normal, such as while Explorer
/// starts or a screen is added; after those, each has to wait.
#[derive(Clone, Copy, Debug)]
pub struct Writes {
    last: Instant,
    quick: u32,
    retry: Retry,
}

impl Writes {
    const QUICK: u32 = 4;

    pub fn new(now: Instant) -> Self {
        Self {
            last: now,
            quick: 0,
            retry: Retry::new(now),
        }
    }

    /// `None` to write now, otherwise how long to wait.
    pub fn next(&mut self, now: Instant) -> Option<Duration> {
        if now.saturating_duration_since(self.last) > self.retry.wait * 2 {
            *self = Self::new(now);
        }
        if self.quick < Self::QUICK {
            self.quick += 1;
            self.retry.claimed = now;
        } else if let Some(wait) = self.retry.lost(now) {
            return Some(wait);
        }
        self.last = now;
        None
    }
}

pub fn visibility_diff(previous: bool, current: bool) -> Option<bool> {
    (previous != current).then_some(previous)
}

/// Keep a full-window region the size of the taskbar after a display change.
pub fn restored_region(region: Option<Rect>, previous: Rect, current: Rect) -> Option<Rect> {
    let full = |rect: Rect| Rect {
        right: rect.right - rect.left,
        bottom: rect.bottom - rect.top,
        ..Rect::default()
    };
    if region == Some(full(previous)) {
        Some(full(current))
    } else {
        region
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_other_state_bits() {
        for (state, expected) in [(0, 1), (1, 1), (2, 3), (3, 3), (4, 5), (5, 5), (6, 7), (7, 7)] {
            assert_eq!(hidden_state(state), expected);
        }
    }

    #[test]
    fn visibility_is_idempotent() {
        assert_eq!(visibility_diff(true, false), Some(true));
        assert_eq!(visibility_diff(false, true), Some(false));
        assert_eq!(visibility_diff(false, false), None);
        assert_eq!(visibility_diff(true, true), None);
    }

    #[test]
    fn restores_full_window_regions_at_the_current_size() {
        let previous = Rect {
            left: -2560,
            top: 1380,
            right: 0,
            bottom: 1440,
        };
        let region = Rect {
            right: 2560,
            bottom: 60,
            ..Rect::default()
        };
        for (width, height) in [(3840, 90), (1920, 40), (60, 1440), (2560, 60)] {
            let current = Rect {
                left: 100,
                top: -200,
                right: 100 + width,
                bottom: -200 + height,
            };
            assert_eq!(
                restored_region(Some(region), previous, current),
                Some(Rect {
                    right: width,
                    bottom: height,
                    ..Rect::default()
                })
            );
            assert_eq!(restored_region(None, previous, current), None);
            for custom in [
                Rect { right: 2500, ..region },
                Rect { bottom: 50, ..region },
                Rect { left: 1, ..region },
                Rect { top: 1, ..region },
                Rect::default(),
            ] {
                assert_eq!(restored_region(Some(custom), previous, current), Some(custom));
            }
        }
    }

    #[test]
    fn reclaims_only_taskbar_edge() {
        let monitor = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let work = Rect {
            top: 30,
            bottom: 1040,
            ..monitor
        };
        let bar = Rect { top: 1040, ..monitor };
        assert_eq!(reclaimed_work(monitor, work, bar), Rect { bottom: 1080, ..work });
        let unrelated = Rect {
            left: -1000,
            right: -900,
            top: 500,
            bottom: 600,
        };
        assert_eq!(reclaimed_work(monitor, work, unrelated), work);
        let left = Rect {
            right: -1880,
            ..monitor
        };
        let work = Rect { left: -1880, ..monitor };
        assert_eq!(reclaimed_work(monitor, work, left), monitor);
        let top = Rect { bottom: 40, ..monitor };
        assert_eq!(reclaimed_work(monitor, Rect { top: 40, ..monitor }, top), monitor);
        let right = Rect { left: -40, ..monitor };
        assert_eq!(reclaimed_work(monitor, Rect { right: -40, ..monitor }, right), monitor);
    }

    #[test]
    fn the_pixel_is_the_outermost_one_on_the_docks_edge() {
        let monitor = Rect {
            left: -1920,
            top: -1080,
            right: 0,
            bottom: 0,
        };
        for (edge, pixel, work) in [
            (
                Edge::Bottom,
                Rect { top: -1, ..monitor },
                Rect { bottom: -1, ..monitor },
            ),
            (
                Edge::Left,
                Rect {
                    right: -1919,
                    ..monitor
                },
                Rect { left: -1919, ..monitor },
            ),
            (Edge::Right, Rect { left: -1, ..monitor }, Rect { right: -1, ..monitor }),
        ] {
            assert_eq!(edge_pixel(monitor, edge), pixel);
            assert!(!edge_is_free(monitor, monitor, edge));
            assert!(edge_is_free(monitor, work, edge));
        }
    }

    #[test]
    fn reclaiming_the_taskbars_strip_leaves_the_pixel() {
        let monitor = Rect {
            left: 1920,
            right: 3840,
            bottom: 1080,
            ..Rect::default()
        };
        let bar = Rect { top: 1032, ..monitor };
        let kept = Rect {
            bottom: 1079,
            ..monitor
        };
        // Reclaiming alone would take it.
        let mut target = reclaimed_work(monitor, kept, bar);
        assert_eq!(target, monitor);
        keep_edge_pixel(monitor, kept, &mut target, Edge::Bottom);
        assert_eq!(target, kept);
        // The taskbar's own strip is reclaimed up to the pixel.
        let taskbar = Rect {
            bottom: 1032,
            ..monitor
        };
        let mut target = reclaimed_work(monitor, taskbar, bar);
        keep_edge_pixel(monitor, taskbar, &mut target, Edge::Bottom);
        assert_eq!(target, kept);
        // A lost pixel must not be set directly, or Explorer and Wisp would
        // undo each other without end.
        let mut target = reclaimed_work(monitor, monitor, bar);
        keep_edge_pixel(monitor, monitor, &mut target, Edge::Bottom);
        assert_eq!(target, monitor);
    }

    /// Checks once a second for `hours`, with the pixel lost at every check.
    fn claims(retry: &mut Retry, from: Instant, hours: u64) -> usize {
        (1..hours * 3600)
            .filter(|&second| retry.lost(from + Duration::from_secs(second)).is_none())
            .count()
    }

    #[test]
    fn a_pixel_lost_at_once_every_time_is_claimed_ever_less_often() {
        let start = Instant::now();
        let mut retry = Retry::new(start);
        assert!(claims(&mut retry, start, 1) <= 14);
        // Never given up, and at most every ten minutes from then on.
        let later = start + Duration::from_secs(3600);
        assert!((5..=6).contains(&claims(&mut retry, later, 1)));
    }

    #[test]
    fn work_area_writes_come_in_short_bursts_and_then_slow_down() {
        let start = Instant::now();
        let mut writes = Writes::new(start);
        // Undone ten times a second for an hour.
        let count = (0..36_000u64)
            .filter(|&tick| writes.next(start + Duration::from_millis(tick * 100)).is_none())
            .count();
        assert!(count <= 18, "{count}");
        // Quiet for a while: a burst goes through again.
        let later = start + Duration::from_secs(3 * 3600);
        for tick in 0..4 {
            assert_eq!(writes.next(later + Duration::from_millis(tick)), None);
        }
        assert!(writes.next(later + Duration::from_millis(5)).is_some());
    }

    #[test]
    fn a_pixel_lost_once_in_a_while_is_claimed_at_once() {
        let start = Instant::now();
        let mut retry = Retry::new(start);
        for hour in 1..10 {
            assert_eq!(retry.lost(start + Duration::from_secs(hour * 3600)), None);
        }
        let soon = start + Duration::from_secs(9 * 3600 + 1);
        assert_eq!(retry.lost(soon), Some(Duration::from_secs(1)));
    }
}

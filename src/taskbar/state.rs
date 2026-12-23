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

/// Keeps maximized windows one pixel inside the dock's edge.
pub fn reserve_autohide_edge(monitor: Rect, work: &mut Rect, edge: Edge) -> bool {
    let (side, outer, inner) = autohide_edge(monitor, work, edge);
    if *side != outer {
        return false;
    }
    *side = inner;
    true
}

/// The pixel kept free at the dock's edge of one screen.
///
/// Explorer can put the full work area back right after we change it, and
/// every change reaches all open windows. Answering each time would never end
/// and slows the whole desktop down, so the pixel is given up instead.
#[derive(Clone, Copy, Debug)]
pub struct Inset {
    pub edge: Edge,
    set: Instant,
    undone: u8,
}

impl Inset {
    /// An inset undone sooner than this was undone in answer to it.
    const SOON: Duration = Duration::from_secs(5);
    const MOST: u8 = 2;

    pub fn new(edge: Edge, now: Instant) -> Self {
        Self {
            edge,
            set: now,
            undone: 0,
        }
    }

    /// Whether to keep the pixel free, given the screen's current work area.
    pub fn wanted(&mut self, monitor: Rect, mut work: Rect, now: Instant) -> bool {
        let (side, outer, _) = autohide_edge(monitor, &mut work, self.edge);
        if self.undone < Self::MOST && *side == outer {
            let soon = now.saturating_duration_since(self.set) < Self::SOON;
            self.undone = if soon { self.undone + 1 } else { 0 };
            self.set = now;
        }
        self.undone < Self::MOST
    }
}

/// Gives back the pixel if the work area still has our inset.
pub fn release_autohide_edge(monitor: Rect, work: &mut Rect, edge: Edge) {
    let (side, outer, inner) = autohide_edge(monitor, work, edge);
    if *side == inner {
        *side = outer;
    }
}

fn autohide_edge(monitor: Rect, work: &mut Rect, edge: Edge) -> (&mut i32, i32, i32) {
    match edge {
        Edge::Bottom => (&mut work.bottom, monitor.bottom, monitor.bottom - 1),
        Edge::Left => (&mut work.left, monitor.left, monitor.left + 1),
        Edge::Right => (&mut work.right, monitor.right, monitor.right - 1),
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
    fn autohide_insets_only_the_dock_edge_and_gives_it_back() {
        let monitor = Rect {
            left: -1920,
            top: -1080,
            right: 0,
            bottom: 0,
        };
        let work = Rect { top: -1040, ..monitor };
        for (edge, expected) in [
            (Edge::Bottom, Rect { bottom: -1, ..work }),
            (Edge::Left, Rect { left: -1919, ..work }),
            (Edge::Right, Rect { right: -1, ..work }),
        ] {
            let mut target = work;
            assert!(reserve_autohide_edge(monitor, &mut target, edge));
            assert_eq!(target, expected);
            assert!(!reserve_autohide_edge(monitor, &mut target, edge));
            release_autohide_edge(monitor, &mut target, edge);
            assert_eq!(target, work);
        }
    }

    #[test]
    fn an_inset_explorer_keeps_undoing_is_given_up() {
        let monitor = Rect {
            right: 1920,
            bottom: 1080,
            ..Rect::default()
        };
        let mut kept = monitor;
        assert!(reserve_autohide_edge(monitor, &mut kept, Edge::Bottom));
        let start = Instant::now();
        let mut inset = Inset::new(Edge::Bottom, start);
        // While the pixel stays free, nothing counts against it.
        for seconds in 0..10 {
            assert!(inset.wanted(monitor, kept, start + Duration::from_secs(seconds)));
        }
        // Undone once in a while, such as after a display change: set it again.
        for hours in 1..10 {
            assert!(inset.wanted(monitor, monitor, start + Duration::from_secs(hours * 3600)));
        }
        // Undone at once every time: a couple of tries, then never again.
        let fight = start + Duration::from_secs(100 * 3600);
        let mut inset = Inset::new(Edge::Bottom, fight);
        let tries = (1..1000u32)
            .filter(|&n| inset.wanted(monitor, monitor, fight + Duration::from_secs(1) * n))
            .count();
        assert_eq!(tries, 1);
        assert!(!inset.wanted(monitor, monitor, fight + Duration::from_secs(24 * 3600)));
    }

    #[test]
    fn autohide_preserves_a_larger_reservation_on_the_same_edge() {
        let monitor = Rect {
            right: 1920,
            bottom: 1080,
            ..Rect::default()
        };
        let work = Rect {
            bottom: 1040,
            ..monitor
        };
        let mut target = work;
        assert!(!reserve_autohide_edge(monitor, &mut target, Edge::Bottom));
        release_autohide_edge(monitor, &mut target, Edge::Bottom);
        assert_eq!(target, work);
    }
}

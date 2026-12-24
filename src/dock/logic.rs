//! Matching and DIP geometry.

use crate::status_options;
pub use status_options::{STATUS_ITEMS, StatusItem, StatusPlacement};

use crate::config::WindowListMode;
use crate::indexer::AppEntry;

/// The fastest pointer the edge hold follows, in physical pixels a second.
/// A faster step is a jump, not a glide: a pen or touch tap, Remote Desktop,
/// or an app moving the pointer.
const MAX_GLIDE_SPEED: f64 = 10_000.0;
/// An older sample is from before a pause, not from the same motion.
const MAX_SAMPLE_GAP: std::time::Duration = std::time::Duration::from_millis(250);
/// The fast poll's interval: samples closer together still allow this much travel.
const MIN_SAMPLE_GAP: std::time::Duration = std::time::Duration::from_millis(15);

/// Whether the pointer could have glided from `previous` to `current` in
/// `elapsed`, rather than jumped there.
pub fn glided(
    previous: windows::Win32::Foundation::POINT,
    current: windows::Win32::Foundation::POINT,
    elapsed: std::time::Duration,
) -> bool {
    if elapsed > MAX_SAMPLE_GAP {
        return false;
    }
    let distance = f64::from(current.x - previous.x).hypot(f64::from(current.y - previous.y));
    distance <= MAX_GLIDE_SPEED * elapsed.max(MIN_SAMPLE_GAP).as_secs_f64()
}

/// Which screen edge the dock sits on: `dock_edge` in the config.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    /// Along the bottom, with the row running left to right.
    #[default]
    Bottom,
    /// Down the left side, with the row running top to bottom.
    Left,
    /// Down the right side, with the row running top to bottom.
    Right,
}

impl Edge {
    pub fn try_parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "bottom" => Some(Self::Bottom),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    pub fn parse(value: &str) -> Self {
        Self::try_parse(value).unwrap_or_default()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    /// A side edge runs the dock down the screen: its row becomes a column,
    /// and the pointer reaches it along x instead of y.
    pub fn vertical(self) -> bool {
        !matches!(self, Self::Bottom)
    }
}

/// Hold one downward crossing of a shared monitor edge inside the dock's span.
/// All coordinates are physical pixels; right and bottom edges are exclusive.
/// This only decides geometry and never reads or changes the actual pointer.
pub fn bottom_edge_hold(
    monitors: &[windows::Win32::Foundation::RECT],
    previous: windows::Win32::Foundation::POINT,
    current: windows::Win32::Foundation::POINT,
    dock_span: std::ops::Range<i32>,
    already_held: bool,
) -> Option<windows::Win32::Foundation::POINT> {
    use windows::Win32::Foundation::POINT;
    if already_held || current.y <= previous.y || !dock_span.contains(&current.x) {
        return None;
    }
    let contains = |rect: &&windows::Win32::Foundation::RECT, point: POINT| {
        (rect.left..rect.right).contains(&point.x) && (rect.top..rect.bottom).contains(&point.y)
    };
    let upper = monitors.iter().find(|rect| contains(rect, previous))?;
    let lower = monitors.iter().find(|rect| contains(rect, current))?;
    if upper.bottom != lower.top || !(upper.left..upper.right).contains(&current.x) {
        return None;
    }
    // Interpolate the sampled motion: a diagonal must cross the shared edge
    // inside the dock too, rather than merely finish below its horizontal span.
    let fraction = (f64::from(upper.bottom) - f64::from(previous.y)) / (f64::from(current.y) - f64::from(previous.y));
    let crossing_x = f64::from(previous.x) + (f64::from(current.x) - f64::from(previous.x)) * fraction;
    let left = upper.left.max(lower.left).max(dock_span.start);
    let right = upper.right.min(lower.right).min(dock_span.end);
    (crossing_x >= f64::from(left) && crossing_x < f64::from(right)).then_some(POINT {
        x: current.x,
        y: upper.bottom - 1,
    })
}

/// Keep the consumed hold only in the two-pixel band on either side of the seam.
pub fn at_held_edge(
    monitor: windows::Win32::Foundation::RECT,
    cursor: windows::Win32::Foundation::POINT,
    dock_span: &std::ops::Range<i32>,
) -> bool {
    dock_span.contains(&cursor.x) && cursor.y >= monitor.bottom - 2 && cursor.y < monitor.bottom + 2
}

/// How long a paused pointer keeps an open window popup before switching to
/// whatever dock item sits beneath it.
pub const AIM_HOLD_MS: u32 = 160;
/// Follow-up check interval while the pointer glides through open space toward
/// an overhanging preview.
pub const AIM_GLIDE_MS: u32 = 80;
/// Stillness threshold slightly shorter than [`AIM_HOLD_MS`] so an early Win32
/// timer tick resolves on the first wakeup instead of re-arming.
const AIM_STILL: std::time::Duration = std::time::Duration::from_millis(135);
/// Samples older than this belong to an earlier stroke or pause.
const AIM_WINDOW: std::time::Duration = std::time::Duration::from_millis(120);
/// Spacing in DIPs between retained trail anchors so 16 slots cover ~48 DIPs
/// regardless of mouse polling rate or display scale.
const AIM_DECIMATE_DIP: f64 = 3.0;
/// Short lookback in DIPs used to catch downward or outward direction reversals.
const AIM_REVERSE_DIP: f64 = 6.0;
/// Travel in DIPs required before judging shallow upward slope, ensuring even a
/// shallow diagonal has stepped at least one physical pixel vertically.
const AIM_MIN_TRAVEL_DIP: f64 = 10.0;
/// Target chord in DIPs for measuring stroke angle without staircase noise.
const AIM_CHORD_DIP: f64 = 20.0;
/// Maximum step in DIPs that still links a resting origin to a new stroke.
const AIM_ORIGIN_GAP_DIP: f64 = 64.0;
/// Forgiving padding around the popup's outer and top edges, in DIPs.
const AIM_PAD_X_DIP: f64 = 12.0;
const AIM_PAD_TOP_DIP: f64 = 8.0;
/// Bottom inset in DIPs so horizontal dock movement near the gap does not
/// graze the target rectangle.
const AIM_INSET_BOTTOM_DIP: f64 = 8.0;
/// Shallowest upward slope `|dy / dx|` below the popup that counts as heading
/// into a wide preview strip rather than sliding along the dock.
const AIM_MIN_SLOPE: f64 = 0.11;

fn point_in_rect(point: windows::Win32::Foundation::POINT, rect: windows::Win32::Foundation::RECT) -> bool {
    (rect.left..rect.right).contains(&point.x) && (rect.top..rect.bottom).contains(&point.y)
}

fn box_distance_sq(point: windows::Win32::Foundation::POINT, [left, top, right, bottom]: [f64; 4]) -> f64 {
    let (x, y) = (f64::from(point.x), f64::from(point.y));
    let dx = (left - x).max(0.0).max(x - right);
    let dy = (top - y).max(0.0).max(y - bottom);
    dx * dx + dy * dy
}

fn ray_hits_box(ax: f64, ay: f64, dx: f64, dy: f64, [left, top, right, bottom]: [f64; 4]) -> bool {
    let (mut t_min, mut t_max) = (0.0_f64, f64::INFINITY);
    for (origin, dir, min_edge, max_edge) in [(ax, dx, left, right), (ay, dy, top, bottom)] {
        if dir.abs() < 1e-9 {
            if origin < min_edge || origin > max_edge {
                return false;
            }
        } else {
            let inv = 1.0 / dir;
            let (t1, t2) = ((min_edge - origin) * inv, (max_edge - origin) * inv);
            t_min = t_min.max(t1.min(t2));
            t_max = t_max.min(t1.max(t2));
            if t_min > t_max {
                return false;
            }
        }
    }
    true
}

/// Recent screen-space pointer samples for deciding whether diagonal motion is
/// heading toward an open window preview popup.
#[derive(Clone, Default)]
pub struct PointerTrail {
    anchors: [Option<(windows::Win32::Foundation::POINT, std::time::Instant)>; 16],
    len: usize,
    latest: Option<(windows::Win32::Foundation::POINT, std::time::Instant)>,
}

impl PointerTrail {
    pub fn clear(&mut self) {
        self.len = 0;
        self.latest = None;
    }

    pub fn record(&mut self, point: windows::Win32::Foundation::POINT, now: std::time::Instant, scale: f32) {
        let scale = f64::from(scale.max(0.5));
        let decimate = (AIM_DECIMATE_DIP * scale).max(2.0);
        if let Some((last_pt, last_at)) = self.latest {
            if point == last_pt {
                return;
            }
            let elapsed = now.saturating_duration_since(last_at);
            if elapsed > AIM_WINDOW {
                let dist = f64::from(point.x - last_pt.x).hypot(f64::from(point.y - last_pt.y));
                if dist <= AIM_ORIGIN_GAP_DIP * scale || glided(last_pt, point, elapsed) {
                    self.anchors[0] = Some((last_pt, now));
                    self.len = 1;
                    if dist >= decimate {
                        self.anchors[1] = Some((point, now));
                        self.len = 2;
                    }
                } else {
                    self.anchors[0] = Some((point, now));
                    self.len = 1;
                }
                self.latest = Some((point, now));
                return;
            }
            let mut keep = 0;
            while keep + 1 < self.len {
                let (_, at) = self.anchors[keep].unwrap();
                if now.saturating_duration_since(at) <= AIM_WINDOW {
                    break;
                }
                keep += 1;
            }
            if keep > 0 {
                self.anchors.copy_within(keep..self.len, 0);
                self.len -= keep;
            }
            self.latest = Some((point, now));
            let prev_anchor = self.anchors[self.len - 1].unwrap().0;
            if f64::from(point.x - prev_anchor.x).hypot(f64::from(point.y - prev_anchor.y)) < decimate {
                return;
            }
            if self.len == self.anchors.len() {
                self.anchors.copy_within(1.., 0);
                self.len -= 1;
            }
            self.anchors[self.len] = Some((point, now));
            self.len += 1;
            return;
        }
        self.anchors[0] = Some((point, now));
        self.len = 1;
        self.latest = Some((point, now));
    }

    /// Whether the pointer is actively moving toward `popup` (or just stepped
    /// across `anchor`'s edge at the start of an upward stroke).
    pub fn aiming_at(
        &self,
        now: std::time::Instant,
        anchor: windows::Win32::Foundation::RECT,
        popup: windows::Win32::Foundation::RECT,
        scale: f32,
    ) -> bool {
        let Some((curr, last_at)) = self.latest else {
            return false;
        };
        if self.len == 0 || popup.right <= popup.left || popup.bottom <= popup.top {
            return false;
        }
        if now.saturating_duration_since(last_at) >= AIM_STILL {
            return false;
        }
        if point_in_rect(curr, popup) {
            return true;
        }
        let scale = f64::from(scale.max(0.5));
        let raw_popup = [
            f64::from(popup.left),
            f64::from(popup.top),
            f64::from(popup.right),
            f64::from(popup.bottom),
        ];
        // Catch sharp downward or outward reversals over a short recent step.
        let reverse_dist = (AIM_REVERSE_DIP * scale).max(3.0);
        for index in (0..self.len).rev() {
            let (pt, _) = self.anchors[index].unwrap();
            if f64::from(curr.x - pt.x).hypot(f64::from(curr.y - pt.y)) >= reverse_dist {
                if f64::from(curr.y - pt.y) >= (2.0 * scale).round()
                    || box_distance_sq(curr, raw_popup) > box_distance_sq(pt, raw_popup)
                {
                    return false;
                }
                break;
            }
        }
        let min_travel = (AIM_MIN_TRAVEL_DIP * scale).max(4.0);
        let chord_dist = (AIM_CHORD_DIP * scale).max(min_travel);
        let mut origin = self.anchors[0].unwrap().0;
        for index in (0..self.len).rev() {
            let (pt, _) = self.anchors[index].unwrap();
            if f64::from(curr.x - pt.x).hypot(f64::from(curr.y - pt.y)) >= chord_dist {
                origin = pt;
                break;
            }
        }
        let dx = f64::from(curr.x - origin.x);
        let dy = f64::from(curr.y - origin.y);
        let dist = dx.hypot(dy);
        if dist < min_travel {
            // Hold briefly across the first few DIPs leaving the hovered slot
            // unless the stroke is already heading downward away from the popup.
            return dist > 0.0 && dy <= 0.0 && point_in_rect(origin, anchor);
        }
        if curr.y >= popup.bottom && (dy >= 0.0 || (-dy + 0.5 * scale) < dx.abs() * AIM_MIN_SLOPE) {
            return false;
        }
        let target = [
            f64::from(popup.left) - AIM_PAD_X_DIP * scale,
            f64::from(popup.top) - AIM_PAD_TOP_DIP * scale,
            f64::from(popup.right) + AIM_PAD_X_DIP * scale,
            (f64::from(popup.bottom) - AIM_INSET_BOTTOM_DIP * scale).max(f64::from(popup.top) + 1.0),
        ];
        if box_distance_sq(curr, raw_popup) >= box_distance_sq(origin, raw_popup) {
            return false;
        }
        let (ax, ay) = (f64::from(origin.x), f64::from(origin.y));
        ray_hits_box(ax, ay, dx, dy, target) || (dy < 0.0 && ray_hits_box(ax, ay, dx, dy - 0.5 * scale, target))
    }

    /// Applies the bottom-edge aim test in the side edge's local frame, where
    /// "toward the popup" is always upward.
    pub fn aiming_at_edge(
        &self,
        now: std::time::Instant,
        anchor: windows::Win32::Foundation::RECT,
        popup: windows::Win32::Foundation::RECT,
        scale: f32,
        edge: Edge,
    ) -> bool {
        if edge == Edge::Bottom {
            return self.aiming_at(now, anchor, popup, scale);
        }
        let rotate_point = |point: windows::Win32::Foundation::POINT| match edge {
            Edge::Left => windows::Win32::Foundation::POINT {
                x: point.y,
                y: -point.x,
            },
            Edge::Right => windows::Win32::Foundation::POINT { x: point.y, y: point.x },
            Edge::Bottom => point,
        };
        let rotate_rect = |rect: windows::Win32::Foundation::RECT| {
            let points = [
                rotate_point(windows::Win32::Foundation::POINT {
                    x: rect.left,
                    y: rect.top,
                }),
                rotate_point(windows::Win32::Foundation::POINT {
                    x: rect.right,
                    y: rect.top,
                }),
                rotate_point(windows::Win32::Foundation::POINT {
                    x: rect.left,
                    y: rect.bottom,
                }),
                rotate_point(windows::Win32::Foundation::POINT {
                    x: rect.right,
                    y: rect.bottom,
                }),
            ];
            windows::Win32::Foundation::RECT {
                left: points.iter().map(|point| point.x).min().unwrap(),
                top: points.iter().map(|point| point.y).min().unwrap(),
                right: points.iter().map(|point| point.x).max().unwrap(),
                bottom: points.iter().map(|point| point.y).max().unwrap(),
            }
        };
        let mut rotated = self.clone();
        for (point, _) in rotated.anchors.iter_mut().take(rotated.len).flatten() {
            *point = rotate_point(*point);
        }
        if let Some((point, _)) = &mut rotated.latest {
            *point = rotate_point(*point);
        }
        rotated.aiming_at(now, rotate_rect(anchor), rotate_rect(popup), scale)
    }
}

#[cfg(test)]
mod preview_aim_tests {
    use super::{AIM_HOLD_MS, Edge, PointerTrail};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{POINT, RECT};

    const ANCHOR: RECT = RECT {
        left: 936,
        top: 1015,
        right: 984,
        bottom: 1071,
    };
    // Three 212-DIP previews centered above ANCHOR: 660 px wide, 6 px above the dock.
    const POPUP: RECT = RECT {
        left: 630,
        top: 850,
        right: 1290,
        bottom: 1009,
    };

    fn pt(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }

    #[test]
    fn per_pixel_rasterized_diagonals_hold_aim_at_every_dpi_and_start_edge() {
        let base = Instant::now();
        for scale in [1.0_f32, 1.25, 1.5, 2.0, 3.0] {
            let s = |v: i32| (v as f32 * scale).round() as i32;
            let anchor = RECT {
                left: s(ANCHOR.left),
                top: s(ANCHOR.top),
                right: s(ANCHOR.right),
                bottom: s(ANCHOR.bottom),
            };
            let popup = RECT {
                left: s(POPUP.left),
                top: s(POPUP.top),
                right: s(POPUP.right),
                bottom: s(POPUP.bottom),
            };
            // Start from center as well as 1 px inside each side edge of the hovered slot.
            for start in [
                pt(s(960), s(1043)),
                pt(anchor.left, s(1043)),
                pt(anchor.right - 1, s(1043)),
            ] {
                for target in [
                    pt(s(730), s(930)),
                    pt(s(960), s(930)),
                    pt(s(1190), s(930)),
                    pt(s(635), s(995)),
                    pt(s(1285), s(995)),
                ] {
                    let mut trail = PointerTrail::default();
                    trail.record(start, base, scale);
                    let steps = (target.x - start.x).abs().max((target.y - start.y).abs());
                    let mut prev = start;
                    for step in 1..=steps {
                        let t = step as f64 / steps as f64;
                        let cur = pt(
                            (start.x as f64 + (target.x - start.x) as f64 * t).round() as i32,
                            (start.y as f64 + (target.y - start.y) as f64 * t).round() as i32,
                        );
                        if cur == prev {
                            continue;
                        }
                        prev = cur;
                        // Keep the whole 1 px stroke inside AIM_WINDOW as a 1000 Hz mouse does.
                        let now = base + Duration::from_millis(500) + Duration::from_micros(step as u64 * 150);
                        trail.record(cur, now, scale);
                        assert!(
                            trail.aiming_at(now, anchor, popup, scale),
                            "scale={scale} start={start:?} target={target:?} step={step}/{steps} cur={cur:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn horizontal_dock_motion_and_downward_motion_release_immediately() {
        let base = Instant::now();
        for delta in [(24, 0), (-24, 0), (30, -2), (-30, -2), (10, 8), (0, 10)] {
            let mut trail = PointerTrail::default();
            trail.record(pt(960, 1020), base, 1.0);
            let now = base + Duration::from_millis(16);
            trail.record(pt(960 + delta.0, 1020 + delta.1), now, 1.0);
            assert!(!trail.aiming_at(now, ANCHOR, POPUP, 1.0), "delta {delta:?}");
        }

        // Moving diagonally away past the popup's outer edge also releases immediately.
        let mut away = PointerTrail::default();
        away.record(pt(600, 1030), base, 1.0);
        let now = base + Duration::from_millis(16);
        away.record(pt(560, 1000), now, 1.0);
        assert!(!away.aiming_at(now, ANCHOR, POPUP, 1.0));
        // Leaving out the top of the popup after entering it never counts as aiming back in.
        let mut exit_top = PointerTrail::default();
        exit_top.record(pt(740, 1000), base, 1.0);
        exit_top.record(pt(700, 900), base + Duration::from_millis(20), 1.0);
        let exited = base + Duration::from_millis(40);
        exit_top.record(pt(690, 820), exited, 1.0);
        assert!(!exit_top.aiming_at(exited, ANCHOR, POPUP, 1.0));
        // A diagonal stroke that reverses downward releases within a short step.
        let mut reversed = PointerTrail::default();
        reversed.record(pt(960, 1043), base, 1.0);
        reversed.record(pt(995, 1020), base + Duration::from_millis(20), 1.0);
        let down = base + Duration::from_millis(35);
        reversed.record(pt(1002, 1026), down, 1.0);
        assert!(!reversed.aiming_at(down, ANCHOR, POPUP, 1.0));
    }

    #[test]
    fn side_preview_aim_uses_the_dock_edges_local_frame() {
        let base = Instant::now();
        let now = base + Duration::from_millis(20);
        for (edge, anchor, popup, start, current) in [
            (
                Edge::Left,
                RECT {
                    left: 0,
                    top: 500,
                    right: 56,
                    bottom: 556,
                },
                RECT {
                    left: 62,
                    top: 330,
                    right: 722,
                    bottom: 494,
                },
                pt(28, 528),
                pt(58, 500),
            ),
            (
                Edge::Right,
                RECT {
                    left: 1864,
                    top: 500,
                    right: 1920,
                    bottom: 556,
                },
                RECT {
                    left: 1204,
                    top: 330,
                    right: 1858,
                    bottom: 494,
                },
                pt(1892, 528),
                pt(1858, 500),
            ),
        ] {
            let mut trail = PointerTrail::default();
            trail.record(start, base, 1.0);
            trail.record(current, now, 1.0);
            assert!(trail.aiming_at_edge(now, anchor, popup, 1.0, edge), "{edge:?}");
        }
    }

    #[test]
    fn pausing_on_neighboring_slot_or_open_space_expires_within_hold_window() {
        let base = Instant::now();
        let mut trail = PointerTrail::default();
        trail.record(pt(960, 1043), base, 1.0);
        let moved = base + Duration::from_millis(20);
        trail.record(pt(1010, 1025), moved, 1.0);
        assert!(trail.aiming_at(moved, ANCHOR, POPUP, 1.0));
        // Spurious WM_MOUSEMOVE at the exact same pixel does not extend the hold.
        let same_pixel = moved + Duration::from_millis(80);
        trail.record(pt(1010, 1025), same_pixel, 1.0);
        let wakeup = moved + Duration::from_millis(u64::from(AIM_HOLD_MS));
        assert!(!trail.aiming_at(wakeup, ANCHOR, POPUP, 1.0));
        // Even an early Win32 timer tick 15 ms before AIM_HOLD_MS resolves cleanly.
        let early_wakeup = moved + Duration::from_millis(u64::from(AIM_HOLD_MS) - 15);
        assert!(!trail.aiming_at(early_wakeup, ANCHOR, POPUP, 1.0));
        // A stale point inside the popup also expires once AIM_STILL elapses.
        let mut inside = PointerTrail::default();
        inside.record(pt(960, 1020), base, 1.0);
        let entered = base + Duration::from_millis(20);
        inside.record(pt(960, 950), entered, 1.0);
        assert!(!inside.aiming_at(
            entered + Duration::from_millis(u64::from(AIM_HOLD_MS)),
            ANCHOR,
            POPUP,
            1.0
        ));
    }

    #[test]
    fn negative_monitor_coordinates_and_hidpi_scales_preserve_cone_geometry() {
        let base = Instant::now();
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let s = |v: i32| (v as f32 * scale).round() as i32;
            let anchor = RECT {
                left: s(-1200),
                top: s(-80),
                right: s(-1152),
                bottom: s(-24),
            };
            let popup = RECT {
                left: s(-1500),
                top: s(-245),
                right: s(-840),
                bottom: s(-86),
            };
            let mut trail = PointerTrail::default();
            trail.record(pt(s(-1176), s(-50)), base, scale);
            let now = base + Duration::from_millis(20);
            trail.record(pt(s(-1230), s(-72)), now, scale);
            assert!(trail.aiming_at(now, anchor, popup, scale), "scale {scale}");
            let side = base + Duration::from_millis(35);
            trail.record(pt(s(-1090), s(-72)), side, scale);
            assert!(!trail.aiming_at(side, anchor, popup, scale), "scale {scale}");
        }
    }
}

/// The same hold on a side edge: turn the space so the edge the pointer
/// reaches lies at its bottom, reuse [`bottom_edge_hold`], then turn back.
/// A side edge spans y, so the dock's span is still a range of y in screen
/// space and of x once turned, and needs no rescaling.
pub fn edge_hold(
    edge: Edge,
    monitors: &[windows::Win32::Foundation::RECT],
    previous: windows::Win32::Foundation::POINT,
    current: windows::Win32::Foundation::POINT,
    dock_span: std::ops::Range<i32>,
    already_held: bool,
) -> Option<windows::Win32::Foundation::POINT> {
    use windows::Win32::Foundation::{POINT, RECT};
    if edge == Edge::Bottom {
        return bottom_edge_hold(monitors, previous, current, dock_span, already_held);
    }
    // One quarter turn each way: left turns by -90 degrees, right by 90.
    // Left mirrors through -1 - x so the seam pixel stays its own pixel
    // instead of landing one pixel inside the screen.
    let turn = |point: POINT| match edge {
        Edge::Left => POINT {
            x: point.y,
            y: -1 - point.x,
        },
        _ => POINT { x: point.y, y: point.x },
    };
    let back = |point: POINT| match edge {
        Edge::Left => POINT {
            x: -1 - point.y,
            y: point.x,
        },
        _ => POINT { x: point.y, y: point.x },
    };
    let monitors: Vec<RECT> = monitors
        .iter()
        .map(|rect| {
            let a = turn(POINT {
                x: rect.left,
                y: rect.top,
            });
            // Turn the last pixel inside, not the exclusive corner, so the
            // turned rectangle covers exactly the same pixels.
            let b = turn(POINT {
                x: rect.right - 1,
                y: rect.bottom - 1,
            });
            RECT {
                left: a.x.min(b.x),
                top: a.y.min(b.y),
                right: a.x.max(b.x) + 1,
                bottom: a.y.max(b.y) + 1,
            }
        })
        .collect();
    bottom_edge_hold(&monitors, turn(previous), turn(current), dock_span, already_held).map(back)
}

/// Whether the pointer is on the dock, in the gap between it and its edge, or
/// within `slack` of either. `screen` is the dock's own screen, if known: on a
/// stacked setup another screen lies past its edge, and the dock does not
/// reach it, so a pointer there must not keep the dock revealed.
pub fn near_dock(
    edge: Edge,
    dock: windows::Win32::Foundation::RECT,
    screen: Option<windows::Win32::Foundation::RECT>,
    point: windows::Win32::Foundation::POINT,
    slack: i32,
) -> bool {
    point.x >= dock.left - slack
        && point.x < dock.right + slack
        && point.y >= dock.top - slack
        && match edge {
            Edge::Bottom => screen.is_none_or(|screen| point.y < screen.bottom + slack),
            Edge::Left | Edge::Right => point.y < dock.bottom + slack,
        }
}

/// Whether the pointer rests in the two-pixel band at the seam it was held on.
pub fn at_held_edge_on(
    edge: Edge,
    monitor: windows::Win32::Foundation::RECT,
    cursor: windows::Win32::Foundation::POINT,
    dock_span: &std::ops::Range<i32>,
) -> bool {
    if edge == Edge::Bottom {
        return at_held_edge(monitor, cursor, dock_span);
    }
    use windows::Win32::Foundation::{POINT, RECT};
    let turn = |point: POINT| match edge {
        Edge::Left => POINT {
            x: point.y,
            y: -1 - point.x,
        },
        _ => POINT { x: point.y, y: point.x },
    };
    let a = turn(POINT {
        x: monitor.left,
        y: monitor.top,
    });
    // Turn the last pixel inside, not the exclusive corner, so the turned
    // rectangle covers exactly the same pixels.
    let b = turn(POINT {
        x: monitor.right - 1,
        y: monitor.bottom - 1,
    });
    let turned = RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x) + 1,
        bottom: a.y.max(b.y) + 1,
    };
    at_held_edge(turned, turn(cursor), dock_span)
}

#[cfg(test)]
mod edge_tests {
    use super::{Edge, at_held_edge, bottom_edge_hold, glided, near_dock};
    use std::time::Duration;
    use windows::Win32::Foundation::{POINT, RECT};

    const UPPER: RECT = RECT {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1440,
    };
    const LOWER: RECT = RECT {
        left: 390,
        top: 1440,
        right: 2310,
        bottom: 2520,
    };

    fn point(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }

    #[test]
    fn stacked_crossing_holds_at_last_physical_row_at_any_sample_speed() {
        for previous_y in [0, 1300, 1437, 1438, 1439] {
            for current_y in [1440, 1441, 1500, 2519] {
                assert_eq!(
                    bottom_edge_hold(
                        &[UPPER, LOWER],
                        point(1280, previous_y),
                        point(1280, current_y),
                        960..1600,
                        false
                    ),
                    Some(point(1280, 1439))
                );
            }
        }
    }

    #[test]
    fn jumps_and_samples_from_before_a_pause_are_not_glides() {
        let ms = Duration::from_millis;
        // A fast glide, up to 4000 px/s in testing, over one or two polls.
        assert!(glided(point(1280, 1380), point(1280, 1500), ms(30)));
        assert!(glided(point(1280, 1420), point(1280, 1450), ms(15)));
        assert!(glided(point(1280, 1100), point(1280, 1500), ms(100)));
        // Timer polls can come early: the shortest gap still allows a fast step.
        assert!(glided(point(1280, 1400), point(1280, 1500), ms(5)));
        // A tap on the lower screen while the pointer was high on the upper one.
        assert!(!glided(point(1280, 600), point(1280, 2280), ms(15)));
        assert!(!glided(point(1280, 600), point(1280, 2280), ms(100)));
        assert!(!glided(point(1280, 1300), point(1280, 2280), ms(30)));
        // A sideways jump that also crosses.
        assert!(!glided(point(100, 1430), point(1280, 1450), ms(15)));
        // A sample from before an idle pause.
        assert!(!glided(point(1280, 1438), point(1280, 1442), ms(400)));
    }

    #[test]
    fn three_screens_hold_each_shared_edge_but_not_the_last() {
        let top = RECT {
            top: -1080,
            bottom: 0,
            ..UPPER
        };
        let monitors = [top, UPPER, LOWER];
        assert_eq!(
            bottom_edge_hold(&monitors, point(1280, -20), point(1280, 30), 960..1600, false),
            Some(point(1280, -1))
        );
        assert_eq!(
            bottom_edge_hold(&monitors, point(1280, 1400), point(1280, 1500), 960..1600, false),
            Some(point(1280, 1439))
        );
        assert_eq!(
            bottom_edge_hold(&monitors, point(1280, 2500), point(1280, 2520), 960..1600, false),
            None
        );
    }

    #[test]
    fn a_bottom_dock_is_near_only_up_to_its_own_screens_edge() {
        let dock = RECT {
            left: 960,
            top: 1380,
            right: 1600,
            bottom: 1440,
        };
        // On the dock, in the gap under it, and just past the seam.
        for y in [1380, 1420, 1439, 1448] {
            assert!(near_dock(Edge::Bottom, dock, Some(UPPER), point(1280, y), 12), "at {y}");
        }
        // Below the seam lies another screen, not the dock's edge.
        for y in [1460, 1800, 2519] {
            assert!(
                !near_dock(Edge::Bottom, dock, Some(UPPER), point(1280, y), 12),
                "at {y}"
            );
        }
        // Beside the dock's span, even on its screen.
        assert!(!near_dock(Edge::Bottom, dock, Some(UPPER), point(400, 1439), 12));
    }

    #[test]
    fn a_side_dock_is_near_across_and_along_its_rect() {
        let dock = RECT {
            left: 0,
            top: 500,
            right: 44,
            bottom: 900,
        };
        // In the gap left of the dock, and over it.
        assert!(near_dock(Edge::Left, dock, Some(UPPER), point(-5, 700), 12));
        assert!(near_dock(Edge::Left, dock, Some(UPPER), point(20, 700), 12));
        // Past the gap, or past either end of the dock.
        assert!(!near_dock(Edge::Left, dock, Some(UPPER), point(-13, 700), 12));
        assert!(!near_dock(Edge::Left, dock, Some(UPPER), point(20, 487), 12));
        assert!(!near_dock(Edge::Left, dock, Some(UPPER), point(20, 912), 12));
    }

    #[test]
    fn isolated_side_by_side_gaps_and_upward_motion_pass_freely() {
        let beside = RECT {
            left: 2560,
            right: 4480,
            top: 0,
            bottom: 1440,
        };
        let gap = RECT { top: 1441, ..LOWER };
        for monitors in [vec![UPPER], vec![UPPER, beside], vec![UPPER, gap]] {
            assert_eq!(
                bottom_edge_hold(&monitors, point(1280, 1400), point(1280, 1500), 960..1600, false),
                None
            );
        }
        assert_eq!(
            bottom_edge_hold(
                &[UPPER, beside],
                point(2550, 1430),
                point(2570, 1435),
                2400..2600,
                false
            ),
            None
        );
        assert_eq!(
            bottom_edge_hold(&[UPPER, LOWER], point(1280, 1500), point(1280, 1400), 960..1600, false),
            None
        );
    }

    #[test]
    fn dock_span_and_actual_shared_width_are_half_open() {
        for (x, expected) in [
            (959, None),
            (960, Some(point(960, 1439))),
            (1599, Some(point(1599, 1439))),
            (1600, None),
            (200, None),
            (2400, None),
        ] {
            assert_eq!(
                bottom_edge_hold(&[UPPER, LOWER], point(x, 1400), point(x, 1500), 960..1600, false),
                expected
            );
        }
        // Both samples can be on screens while the diagonal crosses outside
        // their shared horizontal edge or outside the dock.
        assert_eq!(
            bottom_edge_hold(&[UPPER, LOWER], point(0, 1439), point(1280, 1500), 960..1600, false),
            None
        );
        let offset = RECT {
            left: 2000,
            right: 3920,
            ..LOWER
        };
        assert_eq!(
            bottom_edge_hold(
                &[UPPER, offset],
                point(2200, 1400),
                point(2700, 1500),
                2000..2800,
                false
            ),
            None
        );
    }

    #[test]
    fn second_push_is_free_and_leaving_then_reapproaching_can_hold_again() {
        let monitors = [UPPER, LOWER];
        let held = bottom_edge_hold(&monitors, point(1280, 1400), point(1280, 1500), 960..1600, false).unwrap();
        assert_eq!(
            bottom_edge_hold(&monitors, held, point(1280, 1500), 960..1600, true),
            None
        );
        assert_eq!(
            bottom_edge_hold(&monitors, point(1280, 1400), point(1280, 1500), 960..1600, false),
            Some(held)
        );
    }

    #[test]
    fn consumed_hold_resets_after_leaving_either_side_or_the_dock_span() {
        for y in [1438, 1439, 1440, 1441] {
            assert!(at_held_edge(UPPER, point(1280, y), &(960..1600)));
        }
        for (x, y) in [(1280, 1437), (1280, 1442), (959, 1439), (1600, 1439)] {
            assert!(!at_held_edge(UPPER, point(x, y), &(960..1600)));
        }
    }

    #[test]
    fn mixed_dpi_uses_physical_span_without_rescaling_monitor_coordinates() {
        // Upper is 2560x1440 at 125%; lower is 1920x1080 at 100%, offset 390.
        // A 512 DIP dock on the upper monitor is 640 physical pixels wide.
        assert_eq!(
            bottom_edge_hold(&[UPPER, LOWER], point(1599, 1420), point(1599, 1460), 960..1600, false),
            Some(point(1599, 1439))
        );
        let upper_left = RECT {
            left: -2560,
            right: 0,
            top: -1440,
            bottom: 0,
        };
        let lower_left = RECT {
            left: -2170,
            right: -250,
            top: 0,
            bottom: 1080,
        };
        assert_eq!(
            bottom_edge_hold(
                &[upper_left, lower_left],
                point(-1280, -40),
                point(-1280, 40),
                -1600..-960,
                false
            ),
            Some(point(-1280, -1))
        );
    }
}

/// A window without a verified UAC prompt needs either an app ID or an executable.
pub fn window_slot_id<'a>(exe: &'a str, aumid: Option<&'a str>) -> Option<&'a str> {
    aumid.filter(|id| !id.is_empty()).or((!exe.is_empty()).then_some(exe))
}

/// Duration of the two-beat arrival pulse on an attention slot before settling
/// to a static amber highlight with zero frame-pacer activity.
pub const ATTENTION_PULSE_MS: f32 = 900.0;

/// Picks the frontmost non-satisfied window requesting attention, if any.
pub fn first_attention_window(
    z_order: &[isize],
    mut is_satisfied: impl FnMut(isize) -> bool,
    mut has_attention: impl FnMut(isize) -> bool,
) -> Option<isize> {
    z_order
        .iter()
        .copied()
        .find(|&hwnd| !is_satisfied(hwnd) && has_attention(hwnd))
}

/// Adjusts `scroll` only enough to include `target` within `[scroll .. scroll + capacity)`.
pub fn scroll_into_view(scroll: usize, capacity: usize, target: usize, len: usize) -> usize {
    if capacity == 0 || target >= len {
        return scroll.min(len.saturating_sub(capacity));
    }
    let max_scroll = len.saturating_sub(capacity);
    let clamped = scroll.min(max_scroll);
    if target < clamped {
        target
    } else if target >= clamped + capacity {
        (target + 1 - capacity).min(max_scroll)
    } else {
        clamped
    }
}

/// Side docks can fit one extra slot when the pinned divider leaves the slice.
pub fn scroll_side_into_view(
    scroll: usize,
    capacity: usize,
    target: usize,
    fit: impl Fn(usize) -> (usize, usize),
) -> usize {
    if capacity == 0 {
        return scroll;
    }
    if target < scroll + capacity {
        return target.min(scroll);
    }
    // The divider is shorter than one slot, so at most three offsets need testing.
    let first = scroll.max(target - capacity);
    (first..=target)
        .map(fit)
        .find(|&(start, count)| (start..start + count).contains(&target))
        .map_or(scroll, |(start, _)| start)
}

struct AttentionRequest {
    hwnd: isize,
    started: std::time::Instant,
    order: u64,
}

/// Tracks windows requesting user attention via `SHELLHOOK` (`HSHELL_FLASH`)
/// or verified background UAC prompts until activated, hidden, or destroyed.
#[derive(Default)]
pub struct AttentionTracker {
    entries: std::collections::HashMap<isize, Vec<AttentionRequest>>,
    order: u64,
}

impl AttentionTracker {
    pub fn flash(&mut self, hwnd: isize, source: Option<isize>, now: std::time::Instant) -> bool {
        if hwnd == 0 {
            return false;
        }
        let source = source.filter(|&src| src != 0).unwrap_or(hwnd);
        let requests = self.entries.entry(hwnd).or_default();
        if requests.iter().any(|request| request.hwnd == source) {
            return false;
        }
        self.order += 1;
        requests.push(AttentionRequest {
            hwnd: source,
            started: now,
            order: self.order,
        });
        true
    }

    pub fn clear(&mut self, hwnd: isize) -> bool {
        self.entries.remove(&hwnd).is_some()
    }

    pub fn remove_window(&mut self, hwnd: isize) -> bool {
        self.retain_live(|owner| owner != hwnd, |source| source != hwnd)
    }

    pub fn retain_live(
        &mut self,
        mut keep_window: impl FnMut(isize) -> bool,
        mut keep_source: impl FnMut(isize) -> bool,
    ) -> bool {
        let mut changed = false;
        self.entries.retain(|&owner, requests| {
            if !keep_window(owner) {
                changed = true;
                return false;
            }
            let before = requests.len();
            requests.retain(|request| request.hwnd == owner || keep_source(request.hwnd));
            changed |= requests.len() != before;
            !requests.is_empty()
        });
        changed
    }

    pub fn any(&self, mut predicate: impl FnMut(isize) -> bool) -> bool {
        self.entries.keys().copied().any(&mut predicate)
    }

    pub fn contains(&self, hwnd: isize) -> bool {
        self.entries.contains_key(&hwnd)
    }

    pub fn newest_slot(
        &self,
        windows: impl IntoIterator<Item = (usize, isize)>,
        mut is_satisfied: impl FnMut(isize) -> bool,
    ) -> Option<usize> {
        windows
            .into_iter()
            .filter_map(|(slot, hwnd)| {
                let request = self.entries.get(&hwnd)?.last()?;
                (!is_satisfied(hwnd)).then_some((slot, request.order))
            })
            .max_by_key(|&(_, order)| order)
            .map(|(slot, _)| slot)
    }

    /// Returns the owned dialog/popup `HWND` that originated `hwnd`'s attention, if any.
    pub fn source(&self, hwnd: isize) -> Option<isize> {
        self.entries
            .get(&hwnd)?
            .iter()
            .rev()
            .find_map(|request| (request.hwnd != hwnd).then_some(request.hwnd))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `Some(0.0..=1.0)` when any window in `hwnds` requests attention,
    /// smoothly pulsing twice on arrival and resting at `0.0` afterwards.
    pub fn pulse_at(&self, hwnds: impl IntoIterator<Item = isize>, now: std::time::Instant) -> Option<f32> {
        let started = hwnds
            .into_iter()
            .filter_map(|hwnd| self.entries.get(&hwnd)?.last().map(|request| request.started))
            .max()?;
        let t = crate::motion::elapsed_ms(started, now) / ATTENTION_PULSE_MS;
        Some(if t >= 1.0 {
            0.0
        } else {
            0.5 - 0.5 * (t * 2.0 * std::f32::consts::TAU).cos()
        })
    }

    pub fn animating(&self, now: std::time::Instant) -> bool {
        self.entries
            .values()
            .filter_map(|requests| requests.last())
            .any(|request| crate::motion::elapsed_ms(request.started, now) < ATTENTION_PULSE_MS)
    }
}

#[cfg(test)]
mod attention_tests {
    use super::{ATTENTION_PULSE_MS, AttentionTracker, first_attention_window, scroll_into_view};
    use std::time::{Duration, Instant};

    #[test]
    fn repeated_flashes_stay_lit_without_restarting_arrival_pulse_until_cleared() {
        let base = Instant::now();
        let mut tracker = AttentionTracker::default();
        assert!(!tracker.flash(0, None, base));
        assert!(tracker.is_empty());

        assert!(tracker.flash(101, None, base));
        assert!(tracker.contains(101));

        let later = base + Duration::from_secs(5);
        assert!(!tracker.flash(101, None, later));
        assert!(!tracker.animating(later));
        assert_eq!(tracker.pulse_at([101], later), Some(0.0));
        assert!(tracker.contains(101));
        assert!(tracker.clear(101));
        assert!(!tracker.clear(101));
        assert!(tracker.is_empty());
    }

    #[test]
    fn owned_dialog_attention_tracks_popup_lifetime_and_clears_with_popup() {
        let base = Instant::now();
        let mut tracker = AttentionTracker::default();

        // Owned security dialog `909` attached to owner window `505`: closing `909`
        // while `505` remains open clears attention automatically.
        assert!(tracker.flash(505, Some(909), base));
        assert_eq!(tracker.source(505), Some(909));
        assert!(tracker.any(|hwnd| hwnd == 505));
        assert!(!tracker.retain_live(|hwnd| hwnd == 505, |src| src == 909));
        assert!(tracker.contains(505));
        assert!(tracker.retain_live(|hwnd| hwnd == 505, |_| false));
        assert!(tracker.is_empty());

        // Destroying the only requester also clears its owner entry.
        assert!(tracker.flash(505, Some(909), base));
        assert!(tracker.remove_window(909));
        assert!(tracker.is_empty());
    }

    #[test]
    fn removing_a_requesting_dialog_keeps_other_requests_from_the_same_owner() {
        let now = Instant::now();
        let mut tracker = AttentionTracker::default();
        assert!(tracker.flash(10, None, now));
        assert!(tracker.flash(10, Some(20), now));
        assert!(tracker.flash(10, Some(30), now));
        assert!(!tracker.flash(10, Some(20), now));
        assert_eq!(tracker.source(10), Some(30));

        assert!(tracker.remove_window(30));
        assert_eq!(tracker.source(10), Some(20));
        assert!(tracker.retain_live(|owner| owner == 10, |_| false));
        assert_eq!(tracker.source(10), None);
        assert!(tracker.contains(10));
        assert!(tracker.clear(10));
        assert!(tracker.is_empty());
    }

    #[test]
    fn newest_pending_request_wins_even_when_arrivals_share_a_timestamp() {
        let now = Instant::now();
        let mut tracker = AttentionTracker::default();
        tracker.flash(10, None, now);
        tracker.flash(20, None, now);
        tracker.flash(10, Some(30), now);
        let slots = [(0, 20), (1, 10)];
        assert_eq!(tracker.newest_slot(slots, |_| false), Some(1));
        assert_eq!(tracker.newest_slot(slots, |hwnd| hwnd == 10), Some(0));
        tracker.remove_window(30);
        assert_eq!(tracker.newest_slot(slots, |_| false), Some(0));
    }

    #[test]
    fn side_attention_scroll_accounts_for_a_divider_entering_or_leaving() {
        use super::{AppLayout, DEFAULT_ORDER, Edge, RowLayout, scroll_side_into_view};
        let row = RowLayout {
            launcher: false,
            button_width: None,
            icon_only: 0,
            apps: AppLayout {
                count: 10,
                pinned: 5,
                edge: Edge::Left,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            status: super::StatusPlacement {
                group: [false; 4],
                icons: [false; 4],
            },
            percent_width: 0.0,
            edge: Edge::Left,
            shown: None,
        };
        let available = row.width(1.0) - 6.0 * super::height(1.0) - row.apps.gap();
        let fit = |offset| {
            let count = row.fit_side(available, 1.0, offset).apps.count;
            (offset.min(row.apps.count - count), count)
        };

        assert_eq!(fit(0), (0, 4));
        assert_eq!(fit(2), (2, 3));
        assert_eq!(scroll_side_into_view(0, 4, 5, fit), 3);
        assert_eq!(scroll_side_into_view(4, 3, 8, fit), 5);
        assert_eq!(scroll_side_into_view(4, 3, 6, fit), 4);
        assert_eq!(scroll_side_into_view(4, 3, 1, fit), 1);
    }

    #[test]
    fn arrival_pulse_peaks_twice_and_parks_after_duration() {
        let base = Instant::now();
        let mut tracker = AttentionTracker::default();
        tracker.flash(404, None, base);
        let at_ms = |ms: f32| base + Duration::from_micros((ms * 1000.0) as u64);

        assert!(tracker.animating(base));
        assert!(tracker.pulse_at([404], base).unwrap().abs() < 1e-4);
        assert!((tracker.pulse_at([404], at_ms(ATTENTION_PULSE_MS * 0.25)).unwrap() - 1.0).abs() < 1e-3);
        assert!(tracker.pulse_at([404], at_ms(ATTENTION_PULSE_MS * 0.50)).unwrap().abs() < 1e-3);
        assert!((tracker.pulse_at([404], at_ms(ATTENTION_PULSE_MS * 0.75)).unwrap() - 1.0).abs() < 1e-3);
        assert!(!tracker.animating(at_ms(ATTENTION_PULSE_MS)));
        assert_eq!(tracker.pulse_at([404], at_ms(ATTENTION_PULSE_MS)), Some(0.0));
        assert_eq!(tracker.pulse_at([999], base), None);
    }

    #[test]
    fn first_attention_window_and_scroll_into_view_reveal_waiting_slots() {
        assert_eq!(
            first_attention_window(&[10, 20], |h| h == 10, |h| matches!(h, 10 | 20)),
            Some(20)
        );
        assert_eq!(first_attention_window(&[10, 20], |_| false, |_| false), None);

        // Already visible in [2..6): leaves scroll untouched.
        assert_eq!(scroll_into_view(2, 4, 4, 10), 2);
        // Above scrolled slice: scrolls up to target.
        assert_eq!(scroll_into_view(5, 4, 2, 10), 2);
        // Below scrolled slice on a short side dock: scrolls down just enough to show target.
        assert_eq!(scroll_into_view(0, 4, 7, 10), 4);
        assert_eq!(scroll_into_view(0, 4, 9, 10), 6);
    }
}

pub const DEFAULT_APP_ICON_SIZE: f32 = 32.0;
pub const MIN_APP_ICON_SIZE: f32 = 24.0;
pub const MAX_APP_ICON_SIZE: f32 = 40.0;
pub const TILE_TOP: f32 = 5.0;
pub const TILE_BOTTOM: f32 = 51.0;
pub const TILE_RADIUS: f32 = 6.0;
pub const ICON_CENTER_Y: f32 = 26.0;
pub const INDICATOR_TOP: f32 = 46.0;

/// A slide from `from` to `to` that already moved at `speed`, per whole slide,
/// as it began.
pub fn slide_value(from: f32, to: f32, progress: f32, speed: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    if t == 0.0 {
        return from;
    }
    if t == 1.0 {
        return to;
    }
    // Showing (towards rest, at 0) settles in; hiding gets out of the way.
    let (curve, slope) = if to < from {
        (crate::motion::Curve::Enter, 5.0)
    } else {
        (crate::motion::Curve::Exit, 0.0)
    };
    crate::motion::carried(from, to, (t, curve.ease(t), slope), speed).clamp(0.0, 1.0)
}

pub fn icon_pixels(dpi: u32, size: f32) -> i32 {
    (size * dpi as f32 / 96.0).round() as i32
}

pub const HEIGHT: f32 = 56.0;
pub const MARGIN: f32 = 9.0;
/// The largest gap below the dock `dock_margin` allows, in DIPs.
pub const MAX_MARGIN: f32 = 24.0;
pub const SLOT: f32 = 44.0;
pub const SIDE_SLOT: f32 = 48.0;
pub const OWN_ICON_W: f32 = 28.0;
/// A plugin's card along the bottom dock: its image, then two lines of text.
pub const CARD_W: f32 = 156.0;

/// Reserve the widest percentage at every value, including missing hardware.
pub fn own_icon_width(item: StatusItem, percent_width: f32, edge: Edge) -> f32 {
    let extra = if edge.vertical() { 4.0 } else { 2.0 };
    match item {
        StatusItem::Sound => (17.0f32.max(percent_width) + extra).min(42.0 + extra),
        StatusItem::Battery => (17.0f32.max(percent_width) + extra).min(46.0 + extra),
        _ => Part::Icon(item).width(edge),
    }
}

/// Only sound's current placement owns volume wheel input.
pub fn wheel_changes_volume(part: Option<Part>, placement: StatusPlacement) -> bool {
    match part {
        Some(Part::Status) => placement.group[StatusItem::Sound as usize],
        Some(Part::Icon(StatusItem::Sound)) => placement.icons[StatusItem::Sound as usize],
        _ => false,
    }
}

pub const PAD: f32 = 5.0;
pub const SEPARATOR: f32 = 5.0;

pub fn layout_scale(app_icon_size: f32) -> f32 {
    app_icon_size / DEFAULT_APP_ICON_SIZE
}

pub fn height(scale: f32) -> f32 {
    HEIGHT * scale
}
/// The gap below the dock, from `dock_margin` in DIPs at the default icon size.
pub fn margin(margin: f32, scale: f32) -> f32 {
    margin.clamp(0.0, MAX_MARGIN) * scale
}
pub fn slot(scale: f32) -> f32 {
    SLOT * scale
}

pub fn dock_cross(edge: Edge, scale: f32) -> f32 {
    if edge.vertical() {
        SIDE_SLOT * scale
    } else {
        height(scale)
    }
}
pub fn pad(scale: f32) -> f32 {
    PAD * scale
}
pub fn separator_width(scale: f32) -> f32 {
    SEPARATOR * scale
}

/// App slots and the optional rule between visible pinned and running apps.
#[derive(Clone, Copy)]
pub struct AppLayout {
    pub count: usize,
    pub pinned: usize,
    pub edge: Edge,
}

impl AppLayout {
    pub fn divider(self) -> bool {
        self.pinned > 0 && self.pinned < self.count
    }
    pub fn gap(self) -> f32 {
        if self.divider() { SEPARATOR } else { 0.0 }
    }
    /// The slot pitch along the dock.
    pub fn step(self, scale: f32) -> f32 {
        if self.edge.vertical() {
            height(scale)
        } else {
            slot(scale)
        }
    }
    /// What a slot spans across the dock.
    pub fn cross(self, scale: f32) -> f32 {
        if self.edge.vertical() {
            SIDE_SLOT * scale
        } else {
            height(scale)
        }
    }
    pub fn left(self, index: usize, scale: f32) -> f32 {
        (PAD + index as f32 * self.step(1.0) + if index > self.pinned { self.gap() } else { 0.0 }) * scale
    }
    /// `y` is measured from the first slot's own edge across the dock.
    pub fn hit(self, x: f32, y: f32, scale: f32) -> Option<usize> {
        if !(0.0..self.cross(scale)).contains(&y) {
            return None;
        }
        (0..=self.count).find(|&i| {
            let left = self.left(i, scale);
            (left..left + self.step(scale)).contains(&x)
        })
    }
    /// Clamps a drag to an app slot, including the divider and outside edges.
    pub fn slot_at(self, x: f32, scale: f32) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        let x = x.clamp(
            self.left(1, scale),
            self.left(self.count, scale) + self.step(scale) - 0.01,
        );
        self.hit(x, 0.0, scale).or(Some(
            if x < self.left(self.pinned + 1, scale) - separator_width(scale) / 2.0 {
                self.pinned
            } else {
                self.pinned + 1
            },
        ))
    }

    /// The divider's midpoint separates groups. Empty groups have an edge target.
    pub fn drop_target(self, x: f32, scale: f32, scroll: usize, pins: usize) -> Option<DropTarget> {
        let mut index = self.slot_at(x, scale)? - 1 + scroll;
        let boundary = if pins == 0 {
            self.left(1, scale) + self.step(scale) / 2.0
        } else if pins < scroll {
            f32::NEG_INFINITY
        } else if pins >= scroll + self.count {
            self.left(pins - scroll, scale) + self.step(scale)
        } else {
            self.left(pins - scroll + 1, scale) - self.gap() * scale / 2.0
        };
        let pinned = x < boundary;
        // The pin side of the gap appends to the pins instead of replacing the last pin's slot.
        if pinned && self.divider() && x >= self.left(self.pinned, scale) + self.step(scale) {
            index = pins;
        }
        Some(DropTarget { index, pinned })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DropTarget {
    pub index: usize,
    pub pinned: bool,
}

/// Moves an app and returns the new pin count, keeping both groups contiguous.
pub fn move_app<T>(items: &mut Vec<T>, from: usize, target: DropTarget, pins: usize) -> usize {
    if from >= items.len() || target.index >= items.len() {
        return pins;
    }
    let remaining_pins = pins - usize::from(from < pins);
    let to = if target.pinned {
        target.index.min(remaining_pins)
    } else {
        target.index.max(remaining_pins)
    };
    move_item(items, from, to);
    remaining_pins + usize::from(target.pinned)
}

/// Moves an item, shifting the ones between.
pub fn move_item<T>(items: &mut Vec<T>, from: usize, to: usize) {
    if from != to && from < items.len() && to < items.len() {
        let item = items.remove(from);
        items.insert(to, item);
    }
}

/// Blocks in the dock's saved row order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Launcher,
    Apps,
    Tray,
    Status,
    Icon(StatusItem),
    Clock,
    Plugin(crate::plugins::SectionKey),
}

pub const DEFAULT_ORDER: [Section; 9] = [
    Section::Launcher,
    Section::Apps,
    Section::Tray,
    Section::Status,
    Section::Icon(StatusItem::Sound),
    Section::Icon(StatusItem::Battery),
    Section::Icon(StatusItem::Wifi),
    Section::Icon(StatusItem::Bluetooth),
    Section::Clock,
];

impl Section {
    pub fn name(&self) -> &str {
        match self {
            Self::Launcher => "launcher",
            Self::Apps => "apps",
            Self::Tray => "tray",
            Self::Status => "status",
            Self::Icon(item) => item.name(),
            Self::Clock => "clock",
            Self::Plugin(id) => id.as_str(),
        }
    }
}

/// Duplicate and unrecognized built-in names disappear. Plugin IDs survive. An omitted block goes after the block
/// it follows by default, so a section added in a later version starts in its usual place.
pub fn section_order<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<Section> {
    let mut order = Vec::with_capacity(9);
    for section in names.into_iter().filter_map(|name| {
        DEFAULT_ORDER
            .into_iter()
            .find(|section| section.name() == name)
            .or_else(|| crate::plugins::SectionKey::parse(name).map(Section::Plugin))
    }) {
        if !order.contains(&section) {
            order.push(section);
        }
    }
    for (i, section) in DEFAULT_ORDER.into_iter().enumerate() {
        if !order.contains(&section) {
            let at = match i {
                0 => 0,
                _ => order.iter().position(|&item| item == DEFAULT_ORDER[i - 1]).unwrap() + 1,
            };
            order.insert(at, section);
        }
    }
    order
}

pub fn move_section(order: &mut [Section], section: Section, target: Section) {
    let from = order.iter().position(|&item| item == section).unwrap();
    let to = order.iter().position(|&item| item == target).unwrap();
    if from < to {
        order[from..=to].rotate_left(1);
    } else {
        order[to..=from].rotate_right(1);
    }
}

/// What an app drag at one place does: reorder inside the apps, or carry the
/// whole apps section once it crosses into a neighbour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppDrag {
    Reorder,
    Group,
}

/// One padded row, with section gaps only outside adjacent own-icon clusters.
#[derive(Clone, Copy)]
pub struct RowLayout<'a> {
    /// The search button in slot 0. Without it the apps start at slot 1 and nothing is hit at 0.
    pub launcher: bool,
    pub button_width: Option<f32>,
    /// Visible app buttons (bit = index) that show only an icon among labelled
    /// buttons, like pins with no window on the Windows 11 taskbar.
    pub icon_only: u64,
    pub apps: AppLayout,
    pub order: &'a [Section],
    pub plugins: &'a [crate::plugins::Slots],
    pub plugin_budget: f32,
    pub tray: Option<TrayLayout>,
    pub status: StatusPlacement,
    pub percent_width: f32,
    /// Which screen edge it sits on: a side edge turns the row into a column.
    pub edge: Edge,
    /// Where the blocks show while the dock changes layout, from the window's start.
    pub shown: Option<&'a super::glide::Layout>,
}

impl RowLayout<'_> {
    /// This row, still able to lay out the built-in sections that `older`
    /// had and this one lacks: they may not have closed yet.
    pub fn keeping(self, older: Self) -> Self {
        let mut status = self.status;
        if !status.group.contains(&true) {
            status.group = older.status.group;
        }
        for (icon, was) in status.icons.iter_mut().zip(older.status.icons) {
            *icon |= was;
        }
        Self {
            tray: self.tray.or(older.tray),
            status,
            ..self
        }
    }

    pub fn own_inner_gap(self, scale: f32) -> f32 {
        if self.edge.vertical() { 4.0 * scale } else { 2.0 * scale }
    }

    /// Blocks along the dock, in DIPs from its start: left to right across
    /// the bottom, top to bottom down a side.
    pub fn sections(self, scale: f32) -> impl Iterator<Item = (Section, f32, f32)> {
        let mut x = pad(scale);
        let mut previous = None;
        let mut budget = self.plugin_budget * scale;
        self.order.iter().copied().filter_map(move |section| {
            let width = match section {
                Section::Launcher if self.launcher => self.apps.step(1.0),
                // Icon-only and labelled buttons can differ in width.
                Section::Apps => (1..=self.apps.count).map(|i| self.button_step(i, 1.0)).sum::<f32>() + self.apps.gap(),
                Section::Tray => self.tray.map_or(0.0, |tray| {
                    tray.chevron_width(self.edge) + tray.inline.min(MAX_INLINE) as f32 * Part::Tray(0).width(self.edge)
                }),
                Section::Status if self.status.group.contains(&true) => self.part_along(Part::Status, 1.0),
                Section::Icon(item) if self.status.icons[item as usize] => self.part_along(Part::Icon(item), 1.0),
                Section::Clock => self.part_along(Part::Clock, 1.0),
                Section::Plugin(id) => self.plugin_offset(id, u8::MAX),
                _ => 0.0,
            } * scale;
            if width > 0.0 && matches!(section, Section::Plugin(_)) {
                let cost = width + separator_width(scale);
                if cost > budget {
                    return None;
                }
                budget -= cost;
            }
            if width == 0.0 {
                return None;
            }
            if previous.is_some() {
                x += if matches!((previous, section), (Some(Section::Icon(_)), Section::Icon(_))) {
                    self.own_inner_gap(scale)
                } else {
                    separator_width(scale)
                };
            }
            previous = Some(section);
            let left = x;
            x += width;
            let shown = self.shown.and_then(|shown| shown.block(section));
            Some(shown.map_or((section, left, width), |block| (section, block.left, block.width)))
        })
    }

    pub fn section_left(self, section: Section, scale: f32) -> Option<f32> {
        self.sections(scale)
            .find(|&(item, _, _)| item == section)
            .map(|(_, left, _)| left)
    }

    /// How far the dock runs along its own direction: its width across the
    /// bottom, and its height down a side.
    pub fn width(self, scale: f32) -> f32 {
        self.sections(scale)
            .last()
            .map_or(2.0 * pad(scale), |(_, left, width)| left + width + pad(scale))
    }

    /// Leave room for the built-in controls and one app before allocating
    /// room to optional sections. Side tray icons can move into overflow.
    pub fn with_plugin_budget(mut self, available: f32, scale: f32) -> Self {
        if !self.plugins.is_empty() {
            let mut base = self;
            base.plugins = &[];
            base.apps.count = base.apps.count.min(1);
            base.apps.pinned = base.apps.pinned.min(base.apps.count);
            if self.edge.vertical()
                && let Some(tray) = &mut base.tray
            {
                tray.overflow |= tray.inline != 0;
                tray.inline = 0;
            }
            self.plugin_budget = (available - base.width(scale)).max(0.0) / scale;
        }
        self
    }

    /// Keep side controls visible by moving tray icons into overflow before
    /// taking away app slots.
    pub fn fit_side(mut self, available: f32, scale: f32, scroll: usize) -> Self {
        if let Some(mut tray) = self.tray {
            while tray.inline > 0 && self.width(scale) > available {
                tray.inline -= 1;
                tray.overflow = true;
                self.tray = Some(tray);
            }
        }
        let AppLayout { count, pinned, .. } = self.apps;
        // A count above this bound could never fit, even before the padding.
        self.apps.count = count.min((available / self.apps.step(scale)) as usize);
        loop {
            let start = scroll.min(count - self.apps.count);
            self.apps.pinned = pinned.saturating_sub(start).min(self.apps.count);
            if self.apps.count == 0 || self.width(scale) <= available {
                return self;
            }
            self.apps.count -= 1;
        }
    }

    /// The bar's height across the bottom or its thickness down a side.
    pub fn cross(self, scale: f32) -> f32 {
        if self.edge.vertical() {
            self.button_cross(1, scale)
        } else {
            dock_cross(self.edge, scale)
        }
    }

    pub fn icon_only(self, index: usize) -> bool {
        self.button_width.is_some() && !self.edge.vertical() && index < 64 && self.icon_only >> index & 1 != 0
    }

    /// Where a labelled button shows while the dock changes layout.
    fn shown_button(self, index: usize) -> Option<super::glide::Block<super::glide::ButtonKey>> {
        let at = index.checked_sub(1).filter(|&at| at < self.apps.count)?;
        self.shown?.buttons.get(at).copied()
    }

    pub fn button_step(self, index: usize, scale: f32) -> f32 {
        if let Some(button) = self.shown_button(index) {
            return button.width;
        }
        match self.button_width {
            Some(width) if index != 0 && !self.edge.vertical() && !self.icon_only(index) => width * scale,
            _ => self.apps.step(scale),
        }
    }

    pub fn button_cross(self, index: usize, scale: f32) -> f32 {
        match self.button_width {
            Some(width) if index != 0 && self.edge.vertical() => width * scale,
            _ => self.apps.cross(scale),
        }
    }

    /// The button's rectangle in the dock's along/cross axes.
    pub fn button_rect(self, index: usize, scale: f32) -> [f32; 4] {
        let along = self.left(index, scale);
        let cross = self.button_cross(index, scale);
        let left = self.cross_left(cross, scale);
        [along, left, along + self.button_step(index, scale), left + cross]
    }

    /// Where a block `width` DIPs wide starts across the dock.
    pub fn cross_left(self, width: f32, scale: f32) -> f32 {
        if self.edge.vertical() {
            (self.cross(scale) - width) / 2.0
        } else {
            0.0
        }
    }

    /// Where the apps section puts its first app: after the launcher's slot.
    fn first_app(self, scale: f32) -> f32 {
        self.apps.left(1, scale)
    }

    pub fn left(self, index: usize, scale: f32) -> f32 {
        if index == 0 {
            return self.section_left(Section::Launcher, scale).unwrap_or(pad(scale));
        }
        let start = self.section_left(Section::Apps, scale).unwrap_or(pad(scale));
        if let Some(button) = self.shown_button(index) {
            return start + button.left;
        }
        if self.button_width.is_some() && !self.edge.vertical() {
            let gap = if index > self.apps.pinned {
                self.apps.gap() * scale
            } else {
                0.0
            };
            let width = self.button_width.unwrap_or_default() * scale;
            let below = if index < 64 { (1u64 << index) - 1 } else { u64::MAX };
            let icons = (self.icon_only & below & !1).count_ones() as f32;
            start + (index - 1) as f32 * width - icons * (width - self.apps.step(scale)) + gap
        } else {
            start + self.apps.left(index, scale) - self.first_app(scale)
        }
    }

    /// Icon bounds in the drawing band, before DPI snapping and translation.
    pub fn app_icon_bounds(self, index: usize, along: f32, scale: f32, size: f32, lift: f32) -> [f32; 4] {
        let slot = if self.edge.vertical() {
            self.apps.cross(scale)
        } else {
            self.apps.step(scale)
        };
        let labelled = index != 0 && self.button_width.is_some() && !self.icon_only(index);
        let size = if labelled {
            let width = if self.edge.vertical() {
                self.button_cross(index, scale)
            } else if self.shown_button(index).is_some_and(|button| button.resizing) {
                // The icon keeps the size it ends with while its title opens.
                self.button_width.unwrap_or_default() * scale
            } else {
                self.button_step(index, scale)
            };
            // Let a narrow button give the title some room beside its icon.
            size.min((width - (3.0 * super::presenter::PADDING + 12.0) * scale).max(20.0 * scale))
        } else {
            size
        };
        let (left, right) = if labelled {
            let left = along + super::presenter::PADDING * scale;
            (left, left + size)
        } else {
            (along + (slot - size) / 2.0, along + (slot + size) / 2.0)
        };
        let top = ICON_CENTER_Y * scale - size / 2.0 - lift * scale;
        [left, top, right, top + size]
    }

    pub fn app_exit_left(self, position: f32, scroll: usize, scale: f32) -> f32 {
        let index = position - scroll as f32;
        // An app that left with the last divider keeps its distance from the pins.
        let divided = self.apps.divider() || self.shown.is_some_and(|shown| shown.divider > 0.0);
        let gap = if index >= self.apps.pinned as f32 && divided {
            separator_width(scale)
        } else {
            0.0
        };
        self.left(1, scale) + index * self.apps.step(scale) + gap
    }

    /// `x` runs along the dock; `y` crosses it, from its own near edge.
    pub fn hit(self, x: f32, y: f32, scale: f32) -> Option<usize> {
        (usize::from(!self.launcher)..=self.apps.count)
            .find(|&index| super::motion::contains(self.button_rect(index, scale), x, y))
    }

    pub fn part_left(self, part: Part, scale: f32) -> Option<f32> {
        let (section, offset) = match part {
            Part::Chevron if self.tray.is_some_and(|tray| tray.overflow) => (Section::Tray, 0.0),
            Part::Chevron => return None,
            Part::Tray(index) if self.tray.is_some_and(|tray| index < tray.inline.min(MAX_INLINE)) => {
                let tray = self.tray.unwrap();
                (
                    Section::Tray,
                    tray.chevron_width(self.edge) + index as f32 * part.width(self.edge),
                )
            }
            Part::Tray(_) => return None,
            Part::Status => (Section::Status, 0.0),
            Part::Icon(item) => (Section::Icon(item), 0.0),
            Part::Clock => (Section::Clock, 0.0),
            Part::Plugin(id, index) if self.plugins.iter().any(|slots| slots.id == id && index < slots.parts) => {
                (Section::Plugin(id), self.plugin_offset(id, index))
            }
            Part::Plugin(..) => return None,
        };
        self.section_left(section, scale).map(|left| left + offset * scale)
    }

    /// Across a side dock a block's width is what it spans; along the bottom
    /// it is how far the block runs.
    pub fn part_width(self, part: Part, scale: f32) -> f32 {
        match part {
            Part::Icon(item) => own_icon_width(item, self.percent_width, self.edge) * scale,
            Part::Plugin(id, index) => {
                let compact = index == 0 && self.compact_card(id);
                let width = if compact {
                    if self.edge.vertical() { SIDE_SLOT } else { SLOT }
                } else if !self.edge.vertical() && index == 0 && self.has_card(id) {
                    CARD_W
                } else {
                    Part::Plugin(id, index).width(self.edge)
                };
                // A graph chip is twice a normal button across the bottom dock,
                // so its sparkline has room. Down a side it keeps the square.
                let graphed = !self.edge.vertical()
                    && self
                        .plugins
                        .iter()
                        .any(|slots| slots.id == id && slots.graph == Some(index));
                (if graphed { 2.0 * width } else { width }) * scale
            }
            _ => part.width(self.edge) * scale,
        }
    }

    /// The part's extent across the dock: its own width on a side, the full
    /// dock thickness across the bottom.
    pub fn part_cross(self, part: Part, scale: f32) -> f32 {
        if self.edge.vertical() {
            self.part_width(part, scale)
        } else {
            height(scale)
        }
    }

    /// How far a part runs along the dock: its own width across the bottom
    /// and for the tray down a side, one band for the other side parts.
    /// Whether the plugin section starts with a card.
    pub fn has_card(self, id: crate::plugins::SectionKey) -> bool {
        self.plugins.iter().any(|slots| slots.id == id && slots.card)
    }

    /// Whether the plugin section's card is an app-icon-sized slot.
    pub fn compact_card(self, id: crate::plugins::SectionKey) -> bool {
        self.plugins.iter().any(|slots| slots.id == id && slots.compact)
    }

    /// DIPs from a plugin section's start to its part `index`; past the last
    /// part, the section's width.
    fn plugin_offset(self, id: crate::plugins::SectionKey, index: u8) -> f32 {
        let parts = self
            .plugins
            .iter()
            .find(|slots| slots.id == id)
            .map_or(0, |slots| slots.parts);
        (0..index.min(parts))
            .map(|index| self.part_along(Part::Plugin(id, index), 1.0))
            .sum()
    }

    pub fn part_along(self, part: Part, scale: f32) -> f32 {
        if self.edge.vertical() && !matches!(part, Part::Chevron | Part::Tray(_)) {
            height(scale)
        } else {
            self.part_width(part, scale)
        }
    }

    /// The row's status parts, in order: the notification area while the dock
    /// hosts it, the matrix if anything is in it, the clock, then each item
    /// with an icon of its own. Lazy, because every paint and pointer move asks.
    pub fn parts(self) -> impl DoubleEndedIterator<Item = Part> {
        let StatusPlacement { group, icons } = self.status;
        parts(self.tray)
            .filter(move |&part| part != Part::Status || group.contains(&true))
            .chain(
                STATUS_ITEMS
                    .into_iter()
                    .filter(move |&item| icons[item as usize])
                    .map(Part::Icon),
            )
            .chain(
                self.plugins
                    .iter()
                    .flat_map(|slots| (0..slots.parts).map(move |index| Part::Plugin(slots.id, index))),
            )
    }

    /// Only a hovered standalone icon activates its run's highlight and percentage labels.
    pub fn hovered_icon_span(self, hover: Option<Part>, scale: f32) -> Option<(f32, f32)> {
        let Some(Part::Icon(item)) = hover else {
            return None;
        };
        let mut start = None;
        let mut span = None;
        for (section, left, width) in self.sections(scale) {
            if let Section::Icon(icon) = section {
                let first = *start.get_or_insert(left);
                if icon == item || span.is_some() {
                    span = Some((first, left + width));
                }
            } else if span.is_some() {
                break;
            } else {
                start = None;
            }
        }
        span
    }

    /// Bridge only the gap between adjacent icons, without expanding click targets.
    pub fn icon_gap_hover(self, along: f32, cross: f32, scale: f32) -> Option<Part> {
        let mut previous = None;
        for (section, left, width) in self.sections(scale) {
            let Section::Icon(item) = section else {
                previous = None;
                continue;
            };
            if along < left {
                let (prev, end) = previous?;
                if along < end {
                    return None;
                }
                let part = if along - end < left - along {
                    prev
                } else {
                    Part::Icon(item)
                };
                let extent = self.part_cross(part, scale);
                let origin = self.cross_left(extent, scale);
                return (origin..origin + extent).contains(&cross).then_some(part);
            }
            previous = Some((Part::Icon(item), left + width));
        }
        None
    }

    pub fn part_hit(self, x: f32, y: f32, parts: impl IntoIterator<Item = Part>, scale: f32) -> Option<Part> {
        parts.into_iter().find(|&part| {
            self.part_left(part, scale)
                .is_some_and(|left| self.part_contains(part, scale, left, x, y))
        })
    }

    /// Tests a part at its current along-axis position, including during motion.
    pub fn part_contains(self, part: Part, scale: f32, left: f32, along: f32, cross: f32) -> bool {
        let extent = self.part_cross(part, scale);
        let origin = self.cross_left(extent, scale);
        (left..left + self.part_along(part, scale)).contains(&along) && (origin..origin + extent).contains(&cross)
    }

    /// Gaps belong to their nearest block; no target splits the apps or tray.
    pub fn section_at(self, x: f32, scale: f32) -> Section {
        // At a shared icon edge, agree with part_hit's half-open slots.
        if let Some((section, _, _)) = self
            .sections(scale)
            .find(|&(_, left, width)| (left..left + width).contains(&x))
        {
            return section;
        }
        self.sections(scale)
            .min_by(|(_, a, aw), (_, b, bw)| {
                let distance = |left: f32, width: f32| (left - x).max(0.0).max(x - left - width);
                distance(*a, *aw).total_cmp(&distance(*b, *bw))
            })
            .unwrap()
            .0
    }

    /// Cross a neighboring block's center before shifting it past the dragged block.
    pub fn section_target(self, section: Section, x: f32, scale: f32) -> Section {
        let from = self.order.iter().position(|&item| item == section).unwrap();
        let mut target = section;
        for (item, left, width) in self.sections(scale) {
            let at = self.order.iter().position(|&entry| entry == item).unwrap();
            let center = left + width / 2.0;
            if (at < from && x < center && target == section) || (at > from && x >= center) {
                target = item;
            }
        }
        target
    }

    /// What an app drag at `x` does. Once it carries the apps section it
    /// keeps carrying it until release: the moved section lands under the
    /// pointer, which must not turn the drag back into a reorder.
    pub fn app_drag(self, x: f32, scale: f32, grouped: bool) -> AppDrag {
        if grouped || self.section_target(Section::Apps, x, scale) != Section::Apps {
            AppDrag::Group
        } else {
            AppDrag::Reorder
        }
    }

    pub fn drop_target(self, x: f32, scale: f32, scroll: usize, pins: usize) -> Option<DropTarget> {
        let local = x - self.section_left(Section::Apps, scale)? + self.first_app(scale);
        self.apps.drop_target(local, scale, scroll, pins)
    }
}

/// Pins keep their saved order; running apps keep their first-seen order.
pub fn pinned_first<T>(
    pins: impl IntoIterator<Item = T>,
    mut running: Vec<T>,
    same: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    let mut ordered = Vec::new();
    for pin in pins {
        if let Some(at) = running.iter().position(|item| same(&pin, item)) {
            ordered.push(running.remove(at));
        } else {
            ordered.push(pin);
        }
    }
    ordered.extend(running);
    ordered
}

pub const CHEVRON_W: f32 = 22.0;
pub const TRAY_W: f32 = 27.0;
pub const STATUS_W: f32 = 42.0;
pub const STATUS_CELL: f32 = 18.0;

pub fn status_cell_size(edge: Edge) -> f32 {
    if edge.vertical() { 20.0 } else { STATUS_CELL }
}

/// Top-left of a matrix cell, relative to its slot, in DIPs.
pub fn status_cell(index: usize, edge: Edge) -> (f32, f32) {
    let size = status_cell_size(edge);
    (
        Part::Status.width(edge) / 2.0 - size + (index % 2) as f32 * size,
        HEIGHT / 2.0 - size + (index / 2) as f32 * size,
    )
}
/// Visible matrix cells in home order: each item, its top-left and its size.
pub fn status_cells(group: [bool; 4], edge: Edge) -> impl Iterator<Item = (StatusItem, f32, f32, f32)> {
    let count = group.iter().filter(|&&shown| shown).count();
    let width = Part::Status.width(edge);
    let cell = status_cell_size(edge);
    STATUS_ITEMS
        .into_iter()
        .enumerate()
        .filter(move |&(home, _)| group[home])
        .enumerate()
        .map(move |(shown, (home, item))| {
            let (x, y, size) = match count {
                1 => ((width - 28.0) / 2.0, 14.0, 28.0),
                2 => (width / 2.0 - cell + shown as f32 * cell, (HEIGHT - cell) / 2.0, cell),
                _ => {
                    let (x, y) = status_cell(home, edge);
                    (x, y, cell)
                }
            };
            (item, x, y, size)
        })
}
pub const CLOCK_W: f32 = 78.0;
/// The window list above an app icon: its padding, one row per window, and
/// the widest a row may be before it is clipped, in DIPs.
pub const LIST_PAD: (f32, f32) = (7.0, 3.0);
pub const LIST_ROW: f32 = 22.0;
pub const LIST_TEXT_MAX: f32 = 280.0;
/// Room between a row's text and the edges of its hover highlight.
pub const LIST_TEXT_PAD: f32 = 8.0;
/// Text-list row highlight radius, in DIPs.
pub const LIST_RADIUS: f32 = 5.0;
/// Live window previews, in DIPs: previews sit side by side with titles above.
pub const THUMB_MIN_W: f32 = 144.0;
pub const THUMB_MAX_W: f32 = 260.0;
pub const THUMB_INSET: f32 = 6.0;
pub const THUMB_H: f32 = 112.5;
pub const THUMB_TITLE_H: f32 = 28.0;
pub const THUMB_TILE_H: f32 = THUMB_H + THUMB_TITLE_H + THUMB_INSET;
/// The overflow tile is text only, so it need not be as wide as a preview.
pub const THUMB_MORE_W: f32 = 76.0;
pub const THUMB_PAD: f32 = 6.0;
/// Title chrome and fallback icon metrics, in DIPs.
pub const THUMB_TEXT_OFFSET: f32 = 28.0;
pub const THUMB_ICON: f32 = 16.0;
pub const THUMB_FALLBACK_ICON: f32 = 48.0;
pub const THUMB_DEFAULT_W: f32 = 200.0;
pub const THUMB_CLOSE_GLYPH: f32 = 3.0;
pub const THUMB_CLOSE_INSET: f32 = 3.0;
pub const THUMB_MORE_TEXT_INSET: f32 = 10.0;
pub const THUMB_MUTED_ALPHA: f32 = 0.75;
pub const THUMB_ACTIVE_ALPHA: f32 = 0.5;

/// Snaps all edges to physical pixels, returning DIPs for Direct2D and hits.
pub fn thumbnail_snap(edges: [f32; 4], scale: f32) -> [f32; 4] {
    edges.map(|edge| (edge * scale).round() / scale)
}

/// Preview tiles in rows, in popup DIPs before snapping. A row fills up to
/// the widest the popup may be, then the next row starts below it. The
/// overflow tile, when there is one, comes last.
///
/// The grid only knows a line's length and how lines stack, so a popup
/// beside a side dock can use it as it is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThumbGrid {
    pub rects: Vec<[f32; 4]>,
    pub width: f32,
    pub height: f32,
}

/// Lays out tiles of `widths`, plus the overflow tile with `more`, in rows
/// no wider than `max_width` DIPs. A tile wider than that gets a row alone.
pub fn thumbnail_grid(widths: &[f32], more: bool, max_width: f32) -> ThumbGrid {
    let mut grid = ThumbGrid::default();
    let (mut x, mut y) = (THUMB_PAD, THUMB_PAD);
    for width in widths.iter().copied().chain(more.then_some(THUMB_MORE_W)) {
        if x > THUMB_PAD && x + width + THUMB_PAD > max_width {
            x = THUMB_PAD;
            y += THUMB_TILE_H + THUMB_PAD;
        }
        grid.rects.push([x, y, x + width, y + THUMB_TILE_H]);
        x += width + THUMB_PAD;
        grid.width = grid.width.max(x);
    }
    if !grid.rects.is_empty() {
        grid.height = y + THUMB_TILE_H + THUMB_PAD;
    }
    grid
}

/// The most previews, from the first, that fit in a physical-pixel width and
/// height, with their grid. Any others go behind the overflow tile. `None`
/// when not even one fits.
pub fn thumbnail_fit(widths: &[f32], width: i32, height: i32, scale: f32) -> Option<(usize, ThumbGrid)> {
    let pixels = |dip: f32| (dip * scale).ceil() as i32;
    (1..=widths.len()).rev().find_map(|count| {
        let grid = thumbnail_grid(&widths[..count], count < widths.len(), width as f32 / scale);
        (pixels(grid.width) <= width && pixels(grid.height) <= height).then_some((count, grid))
    })
}

/// Physical-pixel size of a grid's popup.
pub fn thumbnail_size(grid: &ThumbGrid, scale: f32) -> (i32, i32) {
    ((grid.width * scale).ceil() as i32, (grid.height * scale).ceil() as i32)
}

/// Tile bounds, including the overflow tile, snapped to physical pixels.
pub fn thumbnail_rect(grid: &ThumbGrid, index: usize, scale: f32) -> [f32; 4] {
    thumbnail_snap(grid.rects.get(index).copied().unwrap_or_default(), scale)
}

/// Image area shares the tile's snapped edges with rendering and DWM placement.
pub fn thumbnail_preview_rect(grid: &ThumbGrid, index: usize, scale: f32) -> [f32; 4] {
    let [left, top, right, bottom] = thumbnail_rect(grid, index, scale);
    thumbnail_snap(
        [
            left + THUMB_INSET,
            top + THUMB_TITLE_H,
            right - THUMB_INSET,
            bottom - THUMB_INSET,
        ],
        scale,
    )
}

/// Close target occupies the title's trailing square.
pub fn thumbnail_close_rect(grid: &ThumbGrid, index: usize, scale: f32) -> [f32; 4] {
    let [_, top, right, _] = thumbnail_rect(grid, index, scale);
    thumbnail_snap([right - THUMB_TITLE_H, top, right, top + THUMB_TITLE_H], scale)
}

/// Fits a source inside a preview without stretching; zero dimensions have no image.
pub fn preview_fit(sw: usize, sh: usize, dw: usize, dh: usize) -> (usize, usize) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return (0, 0);
    }
    let ratio = (dw as f64 / sw as f64).min(dh as f64 / sh as f64);
    (
        ((sw as f64 * ratio).round() as usize).clamp(1, dw),
        ((sh as f64 * ratio).round() as usize).clamp(1, dh),
    )
}

/// Aspect-derived tile width, bounded for narrow and wide sources.
pub fn thumbnail_tile_width(w: usize, h: usize) -> f32 {
    if w == 0 || h == 0 {
        return THUMB_DEFAULT_W;
    }
    (THUMB_H * w as f32 / h as f32 + 2.0 * THUMB_INSET).clamp(THUMB_MIN_W, THUMB_MAX_W)
}

/// The window tile under a point, of the first `tiles` in the grid. Padding,
/// gaps and the overflow tile hit nothing.
pub fn thumbnail_hit(x: f32, y: f32, grid: &ThumbGrid, tiles: usize, scale: f32) -> Option<usize> {
    (0..tiles.min(grid.rects.len())).find(|&index| {
        let [left, top, right, bottom] = thumbnail_rect(grid, index, scale);
        (left..right).contains(&x) && (top..bottom).contains(&y)
    })
}

/// Only actual window tiles have a close target; overflow is never actionable.
pub fn thumbnail_close_hit(x: f32, y: f32, grid: &ThumbGrid, tiles: usize, index: usize, scale: f32) -> bool {
    if index >= tiles.min(grid.rects.len()) {
        return false;
    }
    let [left, top, right, bottom] = thumbnail_close_rect(grid, index, scale);
    (left..right).contains(&x) && (top..bottom).contains(&y)
}

/// How window titles fill the list: down a column, then the next column to
/// the right. Columns are balanced, and a second one starts only once the
/// first fills the height.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListGrid {
    pub rows: usize,
    pub columns: usize,
}

impl ListGrid {
    pub fn cells(self) -> usize {
        self.rows * self.columns
    }

    /// The column and row of the title at `index`.
    pub fn cell(self, index: usize) -> (usize, usize) {
        let rows = self.rows.max(1);
        (index / rows, index % rows)
    }

    /// The title at a column and row, when that cell is in the grid.
    pub fn index(self, column: usize, row: usize) -> Option<usize> {
        (column < self.columns && row < self.rows).then_some(column * self.rows + row)
    }
}

/// Lays out `count` titles with at most `max_rows` in a column. Columns are
/// `column` physical pixels wide, and as many fit as `width` holds, at least
/// one. Titles beyond the grid's cells go behind "+N more".
pub fn list_grid(count: usize, max_rows: usize, column: i32, width: i32) -> ListGrid {
    if count == 0 || max_rows == 0 {
        return ListGrid::default();
    }
    let max_columns = (width / column.max(1)).max(1) as usize;
    let columns = count.div_ceil(max_rows).min(max_columns);
    ListGrid {
        rows: count.div_ceil(columns).min(max_rows),
        columns,
    }
}

/// Whole rows that fit in a physical-pixel height, including both DIP paddings.
/// The popup rounds to whole physical pixels at fractional scales.
fn list_rows(available: i32, scale: f32, padding: f32, row: f32) -> usize {
    let available = available.max(0) as f32;
    let rows = ((available / scale - 2.0 * padding).max(0.0) / row).floor() as usize;
    if rows > 0 && ((rows as f32 * row + 2.0 * padding) * scale).ceil() > available {
        rows - 1
    } else {
        rows
    }
}

/// Whole rows of window titles that fit in a physical-pixel height.
pub fn window_list_rows(available: i32, scale: f32, padding: f32) -> usize {
    list_rows(available, scale, padding, LIST_ROW)
}

pub fn show_window_list(mode: WindowListMode, windows: usize) -> bool {
    windows > 0
        && (mode == WindowListMode::Always
            || mode == WindowListMode::Multiple && windows > 1
            || mode == WindowListMode::Thumbnails)
}
/// Notification-area icons shown in the dock; the rest are behind the chevron.
pub const MAX_INLINE: usize = 5;
/// Tray icons share the dock's enlarged visual rhythm.
pub const TRAY_ICON: f32 = 18.0;

/// The status parts after the apps, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Opens the notification-area flyout.
    Chevron,
    /// The nth notification-area icon shown in the dock.
    Tray(usize),
    Status,
    Icon(StatusItem),
    Clock,
    Plugin(crate::plugins::SectionKey, u8),
}

impl Part {
    /// The section this part belongs to.
    pub fn section(self) -> Section {
        match self {
            Self::Chevron | Self::Tray(_) => Section::Tray,
            Self::Status => Section::Status,
            Self::Icon(item) => Section::Icon(item),
            Self::Clock => Section::Clock,
            Self::Plugin(id, _) => Section::Plugin(id),
        }
    }

    pub fn width(self, edge: Edge) -> f32 {
        if edge.vertical() {
            return match self {
                Part::Chevron => 28.0,
                Part::Tray(_) | Part::Icon(_) | Part::Plugin(..) => 32.0,
                Part::Status | Part::Clock => SIDE_SLOT,
            };
        }
        match self {
            Part::Chevron => CHEVRON_W,
            Part::Tray(_) => TRAY_W,
            Part::Status => STATUS_W,
            // Plugin buttons sit with the status icons, so they match their width.
            Part::Icon(_) | Part::Plugin(..) => OWN_ICON_W,
            Part::Clock => CLOCK_W,
        }
    }
}

/// Notification icons in the dock and whether any remain in the flyout.
#[derive(Clone, Copy)]
pub struct TrayLayout {
    pub inline: usize,
    pub overflow: bool,
}

impl TrayLayout {
    pub(super) fn chevron_width(self, edge: Edge) -> f32 {
        if self.overflow { Part::Chevron.width(edge) } else { 0.0 }
    }
}

/// The tray, fixed status matrix and clock, in order.
pub fn parts(tray: Option<TrayLayout>) -> impl DoubleEndedIterator<Item = Part> {
    let tray = tray.map(|tray| {
        tray.overflow
            .then_some(Part::Chevron)
            .into_iter()
            .chain((0..tray.inline.min(MAX_INLINE)).map(Part::Tray))
    });
    tray.into_iter().flatten().chain([Part::Status, Part::Clock])
}

/// The notification-area flyout: a grid of cells, as in Windows 11.
pub const FLYOUT_CELL: f32 = 40.0;
pub const FLYOUT_PAD: f32 = 8.0;
pub const FLYOUT_COLUMNS: usize = 5;
/// Space between the flyout and the dock.
pub const FLYOUT_GAP: f32 = 8.0;

/// The flyout's size in DIPs for `count` icons; no icons need no space.
#[cfg(test)]
pub fn flyout_size(count: usize) -> (f32, f32) {
    flyout_size_with_columns(count, FLYOUT_COLUMNS)
}

/// The columns and number of cells that fit beside a side dock.
pub fn side_flyout_grid(count: usize, wide: f32, tall: f32) -> (usize, usize) {
    let cells = |span: f32| ((span - 2.0 * FLYOUT_PAD) / FLYOUT_CELL).floor() as usize;
    let rows = cells(tall);
    let max_columns = cells(wide);
    if rows == 0 || max_columns == 0 {
        return (1, 0);
    }
    let columns = count.div_ceil(rows).clamp(1, max_columns);
    (columns, columns * rows)
}

pub fn flyout_size_with_columns(count: usize, columns: usize) -> (f32, f32) {
    if count == 0 {
        return (0.0, 0.0);
    }
    let columns = count.min(columns.max(1));
    let rows = count.div_ceil(columns);
    (
        2.0 * FLYOUT_PAD + columns as f32 * FLYOUT_CELL,
        2.0 * FLYOUT_PAD + rows as f32 * FLYOUT_CELL,
    )
}

/// The cell's top-left corner.
#[cfg(test)]
pub fn flyout_cell(index: usize) -> (f32, f32) {
    flyout_cell_with_columns(index, FLYOUT_COLUMNS)
}

pub fn flyout_cell_with_columns(index: usize, columns: usize) -> (f32, f32) {
    let columns = columns.max(1);
    (
        FLYOUT_PAD + (index % columns) as f32 * FLYOUT_CELL,
        FLYOUT_PAD + (index / columns) as f32 * FLYOUT_CELL,
    )
}

#[cfg(test)]
pub fn flyout_hit(x: f32, y: f32, count: usize) -> Option<usize> {
    flyout_hit_with_columns(x, y, count, FLYOUT_COLUMNS)
}

pub fn flyout_hit_with_columns(x: f32, y: f32, count: usize, columns: usize) -> Option<usize> {
    if x < FLYOUT_PAD || y < FLYOUT_PAD {
        return None;
    }
    let columns = columns.max(1);
    let column = ((x - FLYOUT_PAD) / FLYOUT_CELL) as usize;
    let index = ((y - FLYOUT_PAD) / FLYOUT_CELL) as usize * columns + column;
    (column < columns && index < count).then_some(index)
}

/// Wheel delta per volume percent, for 2% per 120-delta notch.
pub const WHEEL_PER_PERCENT: i32 = 60;

/// Spends whole percents of the accumulated wheel `delta` on `percent`, and
/// returns the new volume with the leftover delta, for precision touchpads.
pub fn wheel_volume(percent: u32, delta: i32) -> (u32, i32) {
    let steps = delta / WHEEL_PER_PERCENT;
    ((percent as i32 + steps).clamp(0, 100) as u32, delta % WHEEL_PER_PERCENT)
}

/// Spends whole notches of the accumulated wheel `delta` on the apps'
/// `scroll`: a notch down brings the next app in, a notch up the one before,
/// within `max`. Returns the new scroll with the leftover delta, so a
/// precision touchpad's small steps add up to a notch instead of each
/// counting as one.
pub fn wheel_scroll(scroll: usize, max: usize, delta: i32) -> (usize, i32) {
    let notches = delta / WHEEL_NOTCH;
    let by = notches.unsigned_abs() as usize;
    let scroll = if notches < 0 {
        scroll.saturating_add(by).min(max)
    } else {
        scroll.saturating_sub(by)
    };
    (scroll, delta % WHEEL_NOTCH)
}

/// One notch of a mouse wheel, `WHEEL_DELTA`: the travel that scrolls the
/// apps by one or switches one desktop.
pub const WHEEL_NOTCH: i32 = 120;

/// Adds wheel `delta` to the `travel` so far, negative toward the right.
/// Returns whether to switch right or left once a notch is complete, and the
/// travel left over. Turning the wheel back starts over.
pub fn wheel_desktop(travel: i32, delta: i32) -> (Option<bool>, i32) {
    let travel = if travel != 0 && (travel < 0) != (delta < 0) {
        delta
    } else {
        travel + delta
    };
    if travel.abs() >= WHEEL_NOTCH {
        (Some(travel < 0), 0)
    } else {
        (None, travel)
    }
}

fn normalize(path: &str) -> String {
    path.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_start_matches(r"\\?\")
        .to_lowercase()
}

/// Paths must match completely: unrelated programs often share a filename.
pub fn match_app<'a>(apps: &'a [AppEntry], exe: &str, aumid: Option<&str>) -> Option<&'a AppEntry> {
    if let Some(id) = aumid.filter(|s| !s.is_empty())
        && let Some(app) = apps.iter().find(|app| {
            app.id.eq_ignore_ascii_case(id)
                || app
                    .shortcut
                    .as_ref()
                    .and_then(|link| link.app_id.as_deref())
                    .is_some_and(|app_id| app_id.eq_ignore_ascii_case(id))
        })
    {
        return Some(app);
    }
    if exe.is_empty()
        || exe
            .rsplit(['\\', '/'])
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
    {
        return None;
    }
    // An ID names the exact app, so a window that has one is never guessed at.
    let family = package_family(exe).filter(|_| aumid.is_none_or(str::is_empty));
    let exe = normalize(exe);
    apps.iter()
        .find(|app| {
            app.path.as_deref().is_some_and(|path| normalize(path) == exe)
                || normalize(&app.id) == exe
                // Without a distinct AppID, shortcuts to the same exe share the first slot.
                || app.shortcut.as_ref().is_some_and(|link| {
                    (aumid.is_none_or(str::is_empty) || link.app_id.is_none())
                        && link.target.as_deref().is_some_and(|target| {
                            package_family(target).is_none() && normalize(target) == exe
                        })
                })
        })
        // A Store app's exe cannot be started by path, so without an ID fall
        // back to its package's app.
        .or_else(|| package_app(apps, &family?))
}

/// The app of a Store package, from the package's family name, if `apps`
/// holds exactly one. A package with several apps does not say which of them
/// a file in its folder belongs to.
pub fn package_app<'a>(apps: &'a [AppEntry], family: &str) -> Option<&'a AppEntry> {
    let prefix = format!("{}!", family.to_ascii_lowercase());
    let mut found = apps
        .iter()
        .filter(|app| app.id.to_ascii_lowercase().starts_with(&prefix));
    let app = found.next()?;
    found.next().is_none().then_some(app)
}

/// Points pins at a Store app's ID where they still hold a path into its
/// package folder, which Windows refuses to start. Such pins were made before
/// the dock matched Store apps to their IDs. Returns whether a pin changed.
pub fn migrate_packaged_pins(pins: &mut Vec<AppEntry>, apps: &[AppEntry]) -> bool {
    let mut changed = false;
    for pin in pins.iter_mut() {
        if pin.id.contains('!') || pin.shortcut_file().is_some() {
            continue;
        }
        let folder = pin.path.as_deref().unwrap_or(&pin.id);
        let Some(app) = package_family(folder).and_then(|family| package_app(apps, &family)) else {
            continue;
        };
        *pin = app.clone();
        changed = true;
    }
    if changed {
        // Two old pins of one app are now the same pin.
        let mut seen: Vec<String> = Vec::new();
        pins.retain(|pin| {
            let id = pin.id.to_ascii_lowercase();
            !seen.contains(&id) && {
                seen.push(id);
                true
            }
        });
    }
    changed
}

/// A Store app's package family name from its install folder:
/// `…\WindowsApps\Microsoft.WindowsTerminal_1.24.12741.0_x64__8wekyb3d8bbwe\WindowsTerminal.exe`
/// gives `Microsoft.WindowsTerminal_8wekyb3d8bbwe`.
pub fn package_family(exe: &str) -> Option<String> {
    const APPS: &str = r"\windowsapps\";
    let at = exe.to_ascii_lowercase().find(APPS)? + APPS.len();
    let folder = exe.get(at..)?.split('\\').next()?;
    let (full, publisher) = folder.split_once("__")?;
    let name = full.split('_').next()?;
    (!name.is_empty() && !publisher.is_empty()).then(|| format!("{name}_{publisher}"))
}

/// Keeps items in the order they first appeared. The window list arrives in
/// z-order, which changes whenever an app is focused; following it directly
/// made a clicked icon jump to another place in the dock.
pub fn stable_order<T>(previous: &[T], current: Vec<T>, same: impl Fn(&T, &T) -> bool) -> Vec<T> {
    let mut current = current;
    let mut ordered = Vec::with_capacity(current.len());
    for old in previous {
        if let Some(at) = current.iter().position(|new| same(old, new)) {
            ordered.push(current.remove(at));
        }
    }
    ordered.append(&mut current);
    ordered
}

/// Picks the window a dock click should bring forward: the one focused most
/// recently, or the frontmost one in `z_order` before Wisp saw any focus change.
pub fn preferred_window(z_order: &[isize], mut focus_seq: impl FnMut(isize) -> u64) -> Option<isize> {
    z_order
        .iter()
        .copied()
        .enumerate()
        .max_by(|&(ai, a), &(bi, b)| focus_seq(a).cmp(&focus_seq(b)).then_with(|| bi.cmp(&ai)))
        .map(|(_, hwnd)| hwnd)
}

/// Lets repeated shortcuts visit every window as their focus order changes.
pub fn next_window(z_order: &[isize], foreground: isize, mut focus_seq: impl FnMut(isize) -> u64) -> Option<isize> {
    z_order
        .iter()
        .copied()
        .filter(|&hwnd| hwnd != foreground)
        .min_by_key(|&hwnd| focus_seq(hwnd))
}

/// Orders an app's windows back to front with its preferred window last, so
/// minimizing them all leaves the preferred one as the last focused window
/// without briefly activating a window behind it.
pub fn minimize_all_order(z_order: &[isize], mut focus_seq: impl FnMut(isize) -> u64) -> Vec<isize> {
    let preferred = preferred_window(z_order, &mut focus_seq);
    let mut order: Vec<isize> = z_order
        .iter()
        .rev()
        .copied()
        .filter(|&hwnd| Some(hwnd) != preferred)
        .collect();
    if let Some(hwnd) = preferred {
        order.push(hwnd);
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_names_and_orientation_follow_the_config() {
        for (value, edge, name, vertical) in [
            ("bottom", Edge::Bottom, "bottom", false),
            ("LEFT", Edge::Left, "left", true),
            (" right ", Edge::Right, "right", true),
            (" TOP ", Edge::Bottom, "bottom", false),
            ("unknown", Edge::Bottom, "bottom", false),
        ] {
            assert_eq!(Edge::parse(value), edge);
            assert_eq!(edge.name(), name);
            assert_eq!(edge.vertical(), vertical);
        }
    }

    #[test]
    fn flyout_can_fit_more_rows_by_using_the_available_width() {
        assert_eq!(flyout_size_with_columns(11, 3), (136.0, 176.0));
        assert_eq!(flyout_cell_with_columns(4, 3), (48.0, 48.0));
        assert_eq!(flyout_hit_with_columns(49.0, 49.0, 11, 3), Some(4));
        assert_eq!(flyout_hit_with_columns(129.0, 10.0, 11, 3), None);
    }

    #[test]
    fn side_flyout_limits_rows_when_it_runs_out_of_columns() {
        let (columns, capacity) = side_flyout_grid(12, 136.0, 96.0);
        assert_eq!((columns, capacity), (3, 6));
        assert_eq!(flyout_size_with_columns(capacity, columns), (136.0, 96.0));
        assert_eq!(side_flyout_grid(12, 47.0, 96.0).1, 0);
        assert_eq!(flyout_size_with_columns(12, FLYOUT_COLUMNS), (216.0, 136.0));
    }

    #[test]
    fn a_row_keeps_the_sections_an_older_row_was_closing() {
        let row = |tray: bool, group: bool, icon: bool| RowLayout {
            launcher: true,
            button_width: None,
            icon_only: 0,
            apps: AppLayout {
                count: 1,
                pinned: 0,
                edge: Edge::Bottom,
            },
            order: &[],
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: tray.then_some(TrayLayout {
                inline: 2,
                overflow: true,
            }),
            status: StatusPlacement {
                group: [group, false, false, false],
                icons: [false, icon, false, false],
            },
            percent_width: 34.0,
            edge: Edge::Bottom,
            shown: None,
        };
        // Drawn alone, as a section that left is while its place closes.
        let lays_out = |row: RowLayout, section: Section| {
            let order = [section];
            let alone = RowLayout { order: &order, ..row };
            alone
                .sections(1.0)
                .any(|(item, _, width)| item == section && width > 0.0)
                && alone.parts().any(|part| part.section() == section)
        };
        let icon = Section::Icon(STATUS_ITEMS[1]);
        let (first, second, third) = (row(true, true, true), row(false, true, true), row(false, false, false));
        // The row before a second change no longer has what the first one closed.
        assert!(!lays_out(second, Section::Tray));
        let kept = second.keeping(first);
        for section in [Section::Tray, Section::Status, icon] {
            assert!(lays_out(kept, section), "{section:?}");
        }
        // A third change keeps what both changes before it closed.
        let kept = third.keeping(kept);
        for section in [Section::Tray, Section::Status, icon] {
            assert!(lays_out(kept, section), "{section:?}");
        }
        // The newer row's own group wins while it has one.
        let wider = RowLayout {
            status: StatusPlacement {
                group: [true; 4],
                icons: [false; 4],
            },
            ..first
        };
        assert_eq!(second.keeping(wider).status.group, second.status.group);
    }

    #[test]
    fn short_side_rows_overflow_tray_icons_before_reducing_app_slots() {
        let row = RowLayout {
            launcher: true,
            button_width: None,
            icon_only: 0,
            apps: AppLayout {
                count: 1,
                pinned: 0,
                edge: Edge::Left,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: Some(TrayLayout {
                inline: 5,
                overflow: false,
            }),
            status: StatusPlacement {
                group: [true; 4],
                icons: [false; 4],
            },
            percent_width: 34.0,
            edge: Edge::Left,
            shown: None,
        };
        // The side tray keeps a shorter run than the full-height bands.
        let (_, _, run) = row
            .sections(1.0)
            .find(|&(section, _, _)| section == Section::Tray)
            .unwrap();
        assert_eq!(run, 5.0 * 32.0);
        let available = row.width(1.0) - 1.0;
        let fitted = row.fit_side(available, 1.0, 0);
        assert_eq!(fitted.apps.count, 1);
        let tray = fitted.tray.unwrap();
        assert_eq!(tray.inline, 4);
        assert!(tray.overflow);
        assert!(fitted.width(1.0) <= available);

        let shorter = row.fit_side(270.0, 1.0, 0);
        assert_eq!(shorter.apps.count, 0);
        assert_eq!(shorter.tray.unwrap().inline, 0);
        assert!(shorter.tray.unwrap().overflow);
        assert!(shorter.width(1.0) <= 270.0);
    }

    #[test]
    fn side_rows_run_down_in_bands_and_hit_by_cross_coordinate() {
        let row = RowLayout {
            launcher: true,
            button_width: None,
            icon_only: 0,
            apps: AppLayout {
                count: 2,
                pinned: 0,
                edge: Edge::Left,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            status: StatusPlacement {
                group: [false; 4],
                icons: [false; 4],
            },
            percent_width: 34.0,
            edge: Edge::Left,
            shown: None,
        };
        let scale = 1.0;
        assert_eq!(row.apps.step(scale), HEIGHT);
        assert_eq!(row.apps.cross(scale), SIDE_SLOT);
        assert_eq!(row.cross(scale), SIDE_SLOT);
        assert_eq!(row.part_width(Part::Clock, scale), SIDE_SLOT);
        assert_eq!(row.part_along(Part::Clock, scale), HEIGHT);
        assert!(row.width(scale) > row.apps.step(scale) * 3.0);
        let cross = row.cross_left(row.apps.cross(scale), scale);
        assert_eq!(row.hit(row.left(1, scale) + 1.0, cross + 1.0, scale), Some(1));
        assert_eq!(row.hit(row.left(1, scale) + 1.0, SIDE_SLOT, scale), None);
        let without_search = RowLayout {
            launcher: false,
            order: &section_order(["clock", "apps"]),
            ..row
        };
        assert_eq!(
            without_search.app_exit_left(2.0, 2, scale),
            without_search.left(1, scale)
        );
        assert_ne!(
            without_search.app_exit_left(2.0, 2, scale),
            without_search.left(0, scale)
        );
        let bottom = RowLayout {
            edge: Edge::Bottom,
            apps: AppLayout {
                edge: Edge::Bottom,
                ..without_search.apps
            },
            ..without_search
        };
        assert_eq!(bottom.app_exit_left(2.0, 2, scale), bottom.left(1, scale));
        let moving = Part::Tray(0);
        let along = 120.0;
        let center = row.cross(scale) / 2.0;
        assert!(row.part_contains(moving, scale, along, along + 1.0, center));
        assert!(!row.part_contains(moving, scale, along, along + 1.0, 0.0));
        assert!(!row.part_contains(moving, scale, along, along - 1.0, center));
    }

    #[test]
    fn side_edge_holds_a_crossing_inside_the_dock_span() {
        use windows::Win32::Foundation::{POINT, RECT};
        let monitors = [
            RECT {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
        ];
        let held = edge_hold(
            Edge::Right,
            &monitors,
            POINT { x: -8, y: 600 },
            POINT { x: 8, y: 610 },
            400..800,
            false,
        )
        .unwrap();
        assert_eq!(held.x, -1);
        assert!((400..800).contains(&held.y));
        assert_eq!(
            edge_hold(
                Edge::Right,
                &monitors,
                POINT { x: -8, y: 600 },
                POINT { x: 8, y: 610 },
                200..400,
                false,
            ),
            None
        );
        assert!(at_held_edge_on(
            Edge::Right,
            monitors[0],
            POINT { x: -1, y: held.y },
            &(400..800)
        ));
    }

    #[test]
    fn left_side_edge_holds_on_the_seam_pixel() {
        use windows::Win32::Foundation::{POINT, RECT};
        let monitors = [
            RECT {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
        ];
        let held = edge_hold(
            Edge::Left,
            &monitors,
            POINT { x: 8, y: 600 },
            POINT { x: -8, y: 610 },
            400..800,
            false,
        );
        assert_eq!(held.map(|p| p.x), Some(0), "held at");
        let from_seam = edge_hold(
            Edge::Left,
            &monitors,
            POINT { x: 0, y: 600 },
            POINT { x: -8, y: 610 },
            400..800,
            false,
        );
        assert!(from_seam.is_some(), "a sample on the seam pixel x=0 slips through");
    }

    #[test]
    fn own_fixed_widths_drive_all_pointer_geometry() {
        let row = RowLayout {
            launcher: true,
            button_width: None,
            icon_only: 0,
            apps: AppLayout {
                count: 1,
                pinned: 0,
                edge: Edge::Bottom,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            status: StatusPlacement {
                group: [false; 4],
                icons: [true; 4],
            },
            percent_width: 34.0,
            edge: Edge::Bottom,
            shown: None,
        };
        for scale in [0.75, 1.0, 1.25, 2.0] {
            let mut end = None;
            for item in STATUS_ITEMS {
                let part = Part::Icon(item);
                let left = row.part_left(part, scale).unwrap();
                let width = own_icon_width(item, row.percent_width, row.edge) * scale;
                assert_eq!(row.part_width(part, scale), width);
                if let Some(previous) = end {
                    assert_eq!(left, previous + 2.0 * scale);
                    assert_eq!(row.part_hit(left - scale, 28.0 * scale, [part], scale), None);
                }
                assert_eq!(
                    row.part_hit(left + width - 0.1, 28.0 * scale, [part], scale),
                    Some(part)
                );
                assert_eq!(row.part_hit(left + width, 28.0 * scale, [part], scale), None);
                assert_eq!(row.section_at(left + width - 0.1, scale), Section::Icon(item));
                assert_eq!(
                    row.section_target(Section::Apps, left + width / 2.0, scale),
                    Section::Icon(item)
                );
                end = Some(left + width);
            }
            let clock = row.part_left(Part::Clock, scale).unwrap();
            assert_eq!(clock, end.unwrap() + SEPARATOR * scale);
            assert_eq!(row.width(scale), clock + (CLOCK_W + PAD) * scale);
            assert_eq!(row.cross(scale), height(scale));
            assert_eq!(row.part_width(Part::Clock, scale), CLOCK_W * scale);
        }
        let edge = Edge::Bottom;
        assert_eq!(own_icon_width(StatusItem::Sound, 0.0, edge), 19.0);
        assert_eq!(own_icon_width(StatusItem::Sound, 34.0, edge), 36.0);
        assert_eq!(own_icon_width(StatusItem::Battery, 34.0, edge), 36.0);
        assert_eq!(own_icon_width(StatusItem::Sound, 80.0, edge), 44.0);
        assert_eq!(own_icon_width(StatusItem::Battery, 80.0, edge), 48.0);
        for measured in [0.0, 28.0, 80.0] {
            assert!(own_icon_width(StatusItem::Sound, measured, edge) <= 44.0);
            assert!(own_icon_width(StatusItem::Battery, measured, edge) <= 48.0);
            assert_eq!(own_icon_width(StatusItem::Wifi, measured, edge), 28.0);
        }
    }

    #[test]
    fn wheel_volume_follows_sound_placement_only() {
        for (group, own) in [(true, false), (false, true), (false, false)] {
            let placement = StatusPlacement {
                group: [group, true, true, true],
                icons: [own, true, true, true],
            };
            assert_eq!(wheel_changes_volume(Some(Part::Status), placement), group);
            for item in STATUS_ITEMS {
                assert_eq!(
                    wheel_changes_volume(Some(Part::Icon(item)), placement),
                    item == StatusItem::Sound && own
                );
            }
            for part in [None, Some(Part::Clock), Some(Part::Chevron), Some(Part::Tray(0))] {
                assert!(!wheel_changes_volume(part, placement));
            }
        }
    }

    #[test]
    fn own_icons_cluster_in_visible_order_and_keep_individual_targets() {
        let row = RowLayout {
            launcher: true,
            button_width: None,
            icon_only: 0,
            percent_width: 28.0,
            edge: Edge::Bottom,
            apps: AppLayout {
                count: 0,
                pinned: 0,
                edge: Edge::Bottom,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            status: StatusPlacement {
                group: [true, false, false, false],
                icons: [false, false, true, true],
            },
            shown: None,
        };
        for size in [24.0, 32.0, 40.0] {
            let scale = layout_scale(size);
            let sections: Vec<_> = row.sections(scale).collect();
            for pair in sections.windows(2) {
                let gap = if matches!((pair[0].0, pair[1].0), (Section::Icon(_), Section::Icon(_))) {
                    2.0
                } else {
                    SEPARATOR
                };
                assert_eq!(pair[1].1 - pair[0].1 - pair[0].2, gap * scale);
            }
            for item in [StatusItem::Wifi, StatusItem::Bluetooth] {
                let section = Section::Icon(item);
                let part = Part::Icon(item);
                let left = row.part_left(part, scale).unwrap();
                assert_eq!(part.width(row.edge), 28.0);
                assert_eq!(row.section_at(left, scale), section);
                assert_eq!(row.section_at(left + 14.0 * scale, scale), section);
                assert_eq!(
                    row.part_hit(left + 27.0 * scale, 28.0 * scale, [part], scale),
                    Some(part)
                );
            }
            let bt = row.section_left(Section::Icon(StatusItem::Bluetooth), scale).unwrap();
            let wifi = row.section_left(Section::Icon(StatusItem::Wifi), scale).unwrap();
            assert_eq!(row.hovered_icon_span(Some(Part::Status), scale), None);
            let span = Some((wifi.min(bt), wifi.max(bt) + 28.0 * scale));
            for item in [StatusItem::Wifi, StatusItem::Bluetooth] {
                assert_eq!(row.hovered_icon_span(Some(Part::Icon(item)), scale), span);
            }
            let cross = 28.0 * scale;
            for offset in [0.5, 1.0, 1.5] {
                let x = wifi.max(bt) - offset * scale;
                assert_eq!(row.part_hit(x, cross, row.parts(), scale), None);
                let nearest = if offset > 1.0 { wifi.min(bt) } else { wifi.max(bt) };
                assert_eq!(
                    row.icon_gap_hover(x, cross, scale),
                    row.part_hit(nearest, cross, row.parts(), scale)
                );
            }
            assert_eq!(row.icon_gap_hover(wifi.min(bt) - scale, cross, scale), None);
            assert_eq!(row.icon_gap_hover(wifi.max(bt) - scale, -scale, scale), None);
            assert_eq!(
                row.section_target(Section::Icon(StatusItem::Wifi), bt + 14.0 * scale, scale),
                Section::Icon(StatusItem::Bluetooth)
            );
        }
    }

    #[test]
    fn placements_and_cells_keep_home_order() {
        let names = |values: &[&str]| values.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let placement = StatusPlacement::new(
            &names(&["wifi", "bad", "wifi", "sound"]),
            &names(&["wifi", "battery", "battery"]),
        );
        assert_eq!(placement.names(true), ["sound", "wifi"]);
        assert_eq!(placement.names(false), ["battery"]);
        assert!(!placement.visible(StatusItem::Bluetooth));
        // Include the padding and section gaps as well as each visible control.
        for (group, icons, scale, width) in [
            ([false; 4], [false; 4], 1.0, 137.0),
            ([true; 4], [false; 4], 1.0, 184.0),
            ([true; 4], [false; 4], 2.0, 368.0),
            ([false; 4], [true; 4], 1.0, 264.0),
            ([true, true, false, false], [false, false, true, true], 1.0, 247.0),
        ] {
            let row = RowLayout {
                launcher: true,
                button_width: None,
                icon_only: 0,
                percent_width: 28.0,
                edge: Edge::Bottom,
                apps: AppLayout {
                    count: 0,
                    pinned: 0,
                    edge: Edge::Bottom,
                },
                order: &DEFAULT_ORDER,
                plugins: &[],
                plugin_budget: f32::INFINITY,
                tray: None,
                status: StatusPlacement { group, icons },
                shown: None,
            };
            assert_eq!(row.width(scale), width);
        }
        for mask in 0u8..16 {
            let group = std::array::from_fn(|i| mask & (1 << i) != 0);
            let cells: Vec<_> = status_cells(group, Edge::Bottom).collect();
            assert_eq!(cells.len(), mask.count_ones() as usize);
            for (at, &(item, x, y, size)) in cells.iter().enumerate() {
                assert!(group[item as usize]);
                assert!(x + size <= STATUS_W && y + size <= HEIGHT);
                match cells.len() {
                    1 => assert_eq!((x, y, size), (7.0, 14.0, 28.0)),
                    2 => assert_eq!((x, y, size), (3.0 + at as f32 * 18.0, 19.0, 18.0)),
                    _ => assert_eq!((x, y), [(3., 10.), (21., 10.), (3., 28.), (21., 28.)][item as usize]),
                }
            }
            for icons_mask in 0u8..16 {
                let icons = std::array::from_fn(|i| !group[i] && icons_mask & (1 << i) != 0);
                let row = RowLayout {
                    launcher: true,
                    button_width: None,
                    icon_only: 0,
                    percent_width: 28.0,
                    edge: Edge::Bottom,
                    apps: AppLayout {
                        count: 0,
                        pinned: 0,
                        edge: Edge::Bottom,
                    },
                    order: &DEFAULT_ORDER,
                    plugins: &[],
                    plugin_budget: f32::INFINITY,
                    tray: None,
                    status: StatusPlacement { group, icons },
                    shown: None,
                };
                for scale in [0.75, 1.0, 1.25, 2.0] {
                    assert_eq!(row.part_left(Part::Status, scale).is_some(), mask != 0);
                    for item in STATUS_ITEMS {
                        let part = Part::Icon(item);
                        assert_eq!(row.part_left(part, scale).is_some(), icons[item as usize]);
                        if let Some(left) = row.part_left(part, scale) {
                            assert_eq!(
                                row.part_hit(left + OWN_ICON_W * scale / 2.0, HEIGHT * scale / 2.0, [part], scale),
                                Some(part)
                            );
                        }
                    }
                }
            }
        }
        assert_eq!(
            section_order(["wifi", "wifi", "bad", "sound"])
                .iter()
                .map(Section::name)
                .collect::<Vec<_>>(),
            [
                "launcher",
                "apps",
                "tray",
                "status",
                "wifi",
                "bluetooth",
                "clock",
                "sound",
                "battery"
            ]
        );
    }

    #[test]
    fn section_names_and_moves_keep_every_block_once() {
        assert_eq!(section_order([]), DEFAULT_ORDER);
        assert_eq!(
            section_order(["clock", "bad", "clock", "apps"]),
            [
                Section::Launcher,
                Section::Clock,
                Section::Apps,
                Section::Tray,
                Section::Status,
                Section::Icon(StatusItem::Sound),
                Section::Icon(StatusItem::Battery),
                Section::Icon(StatusItem::Wifi),
                Section::Icon(StatusItem::Bluetooth),
            ]
        );
        for source in DEFAULT_ORDER {
            for target in DEFAULT_ORDER {
                let mut order = DEFAULT_ORDER;
                move_section(&mut order, source, target);
                assert_eq!(order.iter().filter(|&&item| item == source).count(), 1);
                assert_eq!(
                    order.iter().position(|&item| item == source),
                    DEFAULT_ORDER.iter().position(|&item| item == target)
                );
                assert_eq!(section_order(order.iter().map(Section::name)), order);
            }
        }
    }

    #[test]
    fn row_geometry_hits_and_gaps_follow_every_order() {
        fn permutations(order: &mut [Section; 9], at: usize, check: &impl Fn([Section; 9])) {
            if at == 5 {
                check(*order);
                return;
            }
            for index in at..5 {
                order.swap(at, index);
                permutations(order, at + 1, check);
                order.swap(at, index);
            }
        }
        let mut order = DEFAULT_ORDER;
        order.swap(4, 8);
        permutations(&mut order, 0, &|order| {
            for scale in [0.75, 1.0, 1.25, 2.0] {
                for tray in [
                    None,
                    Some(TrayLayout {
                        inline: 0,
                        overflow: false,
                    }),
                    Some(TrayLayout {
                        inline: 0,
                        overflow: true,
                    }),
                    Some(TrayLayout {
                        inline: 3,
                        overflow: false,
                    }),
                    Some(TrayLayout {
                        inline: 3,
                        overflow: true,
                    }),
                ] {
                    for (count, pinned) in [(0, 0), (4, 0), (4, 2), (4, 4)] {
                        let row = RowLayout {
                            launcher: true,
                            button_width: None,
                            icon_only: 0,
                            percent_width: 28.0,
                            edge: Edge::Bottom,
                            status: StatusPlacement::default(),
                            apps: AppLayout {
                                count,
                                pinned,
                                edge: Edge::Bottom,
                            },
                            order: &order,
                            plugins: &[],
                            plugin_budget: f32::INFINITY,
                            tray,
                            shown: None,
                        };
                        let parts: Vec<_> = parts(tray).collect();
                        let mut end = pad(scale);
                        for (index, (section, left, width)) in row.sections(scale).enumerate() {
                            assert_eq!(left, end + if index == 0 { 0.0 } else { separator_width(scale) });
                            assert_eq!(row.section_at(left + width / 2.0, scale), section);
                            if index > 0 {
                                let gap = left - separator_width(scale) / 2.0;
                                assert_eq!(row.hit(gap, 10.0, scale), None);
                                assert_eq!(row.part_hit(gap, 10.0, parts.iter().copied(), scale), None);
                            }
                            end = left + width;
                        }
                        assert_eq!(row.width(scale), end + pad(scale));
                        for index in 0..=count {
                            let x = row.left(index, scale) + slot(scale) / 2.0;
                            assert_eq!(row.hit(x, 10.0, scale), Some(index));
                            assert_eq!(row.part_hit(x, 10.0, parts.iter().copied(), scale), None);
                        }
                        for part in &parts {
                            let x = row.part_left(*part, scale).unwrap() + part.width(row.edge) * scale / 2.0;
                            assert_eq!(row.part_hit(x, 10.0, parts.iter().copied(), scale), Some(*part));
                            assert_eq!(row.hit(x, 10.0, scale), None);
                        }
                        if count > 0 {
                            let x = row.left(1, scale) + slot(scale) / 2.0;
                            assert_eq!(row.drop_target(x, scale, 7, 7 + pinned).unwrap().index, 7);
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn plugin_sections_share_layout_hits_and_reorder_on_every_edge() {
        let media = crate::plugins::SectionKey::parse("plugin:media@wisp/main").unwrap();
        let missing = crate::plugins::SectionKey::parse("plugin:missing@wisp/main").unwrap();
        let mut order = section_order([
            "apps",
            "plugin:missing@wisp/main",
            "plugin:media@wisp/main",
            "plugin:media@wisp/main",
            "clock",
        ]);
        let section = Section::Plugin(media);
        assert_eq!(order.iter().filter(|&&item| item == section).count(), 1);
        assert!(order.contains(&Section::Plugin(missing)));
        for edge in [Edge::Bottom, Edge::Left, Edge::Right] {
            for scale in [0.75, 1.0, 1.25, 2.0] {
                let mut row = RowLayout {
                    launcher: true,
                    button_width: None,
                    icon_only: 0,
                    apps: AppLayout {
                        count: 2,
                        pinned: 1,
                        edge,
                    },
                    order: &order,
                    plugins: &[crate::plugins::Slots {
                        id: media,
                        parts: 2,
                        card: false,
                        compact: false,
                        graph: None,
                    }],
                    plugin_budget: f32::INFINITY,
                    tray: None,
                    status: StatusPlacement::default(),
                    percent_width: 28.0,
                    edge,
                    shown: None,
                };
                let (_, start, width) = row.sections(scale).find(|&(item, _, _)| item == section).unwrap();
                let part = Part::Plugin(media, 1);
                let step = row.part_along(part, scale);
                assert_eq!(width, 2.0 * step);
                assert_eq!(row.part_left(part, scale), Some(start + step));
                assert_eq!(
                    row.part_hit(start + step * 1.5, row.cross(scale) / 2.0, row.parts(), scale),
                    Some(part)
                );
                assert_eq!(row.section_at(start + step * 1.5, scale), section);
                assert!(row.section_left(Section::Plugin(missing), scale).is_none());
                let narrow = row.with_plugin_budget(2.0 * pad(scale), scale);
                assert!(narrow.section_left(section, scale).is_none());
                assert!(narrow.section_left(Section::Apps, scale).is_some());
                row.plugins = &[];
                assert!(row.section_left(section, scale).is_none());
            }
        }
        move_section(&mut order, section, Section::Launcher);
        assert_eq!(order[0].name(), "plugin:media@wisp/main");
        assert_eq!(section_order(order.iter().map(Section::name)), order);
    }

    #[test]
    fn a_graph_button_takes_two_slots_across_the_bottom_only() {
        let media = crate::plugins::SectionKey::parse("plugin:media@wisp/main").unwrap();
        let order = section_order(["apps", "plugin:media@wisp/main"]);
        for edge in [Edge::Bottom, Edge::Left, Edge::Right] {
            let row = RowLayout {
                launcher: true,
                button_width: None,
                icon_only: 0,
                apps: AppLayout {
                    count: 2,
                    pinned: 1,
                    edge,
                },
                order: &order,
                plugins: &[crate::plugins::Slots {
                    id: media,
                    parts: 2,
                    card: false,
                    compact: false,
                    graph: Some(1),
                }],
                plugin_budget: f32::INFINITY,
                tray: None,
                status: StatusPlacement::default(),
                percent_width: 28.0,
                edge,
                shown: None,
            };
            let part = Part::Plugin(media, 1);
            let plain = Part::Plugin(media, 1).width(edge);
            let expected = if edge.vertical() { plain } else { 2.0 * plain };
            assert_eq!(row.part_width(part, 1.0), expected, "{edge:?}");
            let (_, start, width) = row
                .sections(1.0)
                .find(|&(item, _, _)| item == Section::Plugin(media))
                .unwrap();
            let first = row.part_along(Part::Plugin(media, 0), 1.0);
            let second = row.part_along(part, 1.0);
            assert_eq!(width, first + second);
            assert_eq!(row.part_left(part, 1.0), Some(start + first));
            let middle = start + first + second / 2.0;
            assert_eq!(row.part_hit(middle, row.cross(1.0) / 2.0, row.parts(), 1.0), Some(part));
        }
    }

    #[test]
    fn plugin_card_without_buttons_occupies_one_hit_target() {
        use wisp_plugin_api::{Action, Card, DockView, Menu, Text};

        let key = crate::plugins::SectionKey::parse("plugin:chrono@wisp/main").unwrap();
        let view = DockView::card_only(
            Text::new("Chrono").unwrap(),
            Card {
                title: Text::new("London").unwrap(),
                subtitle: None,
                app: None,
                art: None,
                icon: None,
                action: Some(Action::Plugin(1)),
                scroll: Some(2),
                swipe: None,
                graph: None,
                layout: wisp_plugin_api::CardLayout::Full,
                indicator: false,
            },
            Menu::default(),
        );
        let order = [Section::Clock, Section::Plugin(key)];
        let plugins = [crate::plugins::Slots::of(key, &view)];
        let part = Part::Plugin(key, 0);
        for edge in [Edge::Bottom, Edge::Left, Edge::Right] {
            let row = RowLayout {
                launcher: false,
                button_width: None,
                icon_only: 0,
                apps: AppLayout {
                    count: 0,
                    pinned: 0,
                    edge,
                },
                order: &order,
                plugins: &plugins,
                plugin_budget: f32::INFINITY,
                tray: None,
                status: StatusPlacement::default(),
                percent_width: 28.0,
                edge,
                shown: None,
            };
            assert_eq!(
                row.parts()
                    .filter(|p| matches!(p, Part::Plugin(..)))
                    .collect::<Vec<_>>(),
                [part]
            );
            let center = row.part_left(part, 1.0).unwrap() + row.part_along(part, 1.0) / 2.0;
            assert_eq!(row.part_hit(center, row.cross(1.0) / 2.0, row.parts(), 1.0), Some(part));
        }
    }

    #[test]
    fn compact_cards_take_an_app_slot_on_every_edge() {
        use wisp_plugin_api::{Action, Card, CardLayout, DockView, Menu, Text};

        let key = crate::plugins::SectionKey::parse("plugin:media@wisp/main").unwrap();
        let view = DockView::card_only(
            Text::new("Song").unwrap(),
            Card {
                title: Text::new("Song").unwrap(),
                subtitle: None,
                app: None,
                art: None,
                icon: None,
                action: Some(Action::Plugin(1)),
                scroll: Some(2),
                swipe: None,
                graph: None,
                layout: CardLayout::Compact,
                indicator: true,
            },
            Menu::default(),
        );
        let slots = crate::plugins::Slots::of(key, &view);
        assert!(slots.card && slots.compact);
        assert_eq!(slots.parts, 1);
        let order = [Section::Clock, Section::Plugin(key)];
        let plugins = [slots];
        let part = Part::Plugin(key, 0);
        for edge in [Edge::Bottom, Edge::Left, Edge::Right] {
            let row = RowLayout {
                launcher: false,
                button_width: None,
                icon_only: 0,
                apps: AppLayout {
                    count: 0,
                    pinned: 0,
                    edge,
                },
                order: &order,
                plugins: &plugins,
                plugin_budget: f32::INFINITY,
                tray: None,
                status: StatusPlacement::default(),
                percent_width: 28.0,
                edge,
                shown: None,
            };
            let expected = if edge.vertical() { SIDE_SLOT } else { SLOT };
            assert_eq!(row.part_width(part, 1.0), expected, "{edge:?}");
            assert_eq!(
                row.part_along(part, 1.0),
                if edge.vertical() { height(1.0) } else { SLOT }
            );
            let (_, start, width) = row
                .sections(1.0)
                .find(|&(item, _, _)| item == Section::Plugin(key))
                .unwrap();
            assert_eq!(width, if edge.vertical() { height(1.0) } else { SLOT });
            assert_eq!(row.part_left(part, 1.0), Some(start));
            let center = start + row.part_along(part, 1.0) / 2.0;
            assert_eq!(row.part_hit(center, row.cross(1.0) / 2.0, row.parts(), 1.0), Some(part));
        }
    }

    #[test]
    fn section_drag_crosses_centers_without_bouncing_back() {
        for source in DEFAULT_ORDER {
            for target in DEFAULT_ORDER {
                let mut order = DEFAULT_ORDER;
                let row = RowLayout {
                    launcher: true,
                    button_width: None,
                    icon_only: 0,
                    percent_width: 28.0,
                    edge: Edge::Bottom,
                    status: StatusPlacement {
                        group: [true; 4],
                        icons: [true; 4],
                    },
                    apps: AppLayout {
                        count: 8,
                        pinned: 2,
                        edge: Edge::Bottom,
                    },
                    order: &DEFAULT_ORDER,
                    plugins: &[],
                    plugin_budget: f32::INFINITY,
                    tray: Some(TrayLayout {
                        inline: 2,
                        overflow: true,
                    }),
                    shown: None,
                };
                let (_, left, width) = row.sections(1.0).find(|&(item, _, _)| item == target).unwrap();
                let from = row.order.iter().position(|&item| item == source).unwrap();
                let to = row.order.iter().position(|&item| item == target).unwrap();
                let x = left + width / 2.0 + if from > to { -0.1 } else { 0.1 };
                let selected = row.section_target(source, x, 1.0);
                assert_eq!(selected, target);
                move_section(&mut order, source, selected);
                let row = RowLayout { order: &order, ..row };
                assert_eq!(row.section_target(source, x, 1.0), source);
            }
        }
    }

    #[test]
    fn matrix_cells_fit_and_hit_one_slot() {
        let parts: Vec<_> = parts(None).collect();
        for scale in [0.75, 1.0, 1.25, 2.0] {
            let row = RowLayout {
                launcher: true,
                button_width: None,
                icon_only: 0,
                percent_width: 28.0,
                edge: Edge::Bottom,
                status: StatusPlacement::default(),
                apps: AppLayout {
                    count: 0,
                    pinned: 0,
                    edge: Edge::Bottom,
                },
                order: &DEFAULT_ORDER,
                plugins: &[],
                plugin_budget: f32::INFINITY,
                tray: None,
                shown: None,
            };
            let left = row.part_left(Part::Status, scale).unwrap();
            for (i, expected) in [(3.0, 10.0), (21.0, 10.0), (3.0, 28.0), (21.0, 28.0)]
                .into_iter()
                .enumerate()
            {
                let (x, y) = status_cell(i, row.edge);
                assert_eq!((x, y), expected);
                assert!(x + STATUS_CELL <= STATUS_W && y + STATUS_CELL <= HEIGHT);
                assert_eq!(
                    row.part_hit(
                        left + (x + 9.0) * scale,
                        (y + 9.0) * scale,
                        parts.iter().copied(),
                        scale
                    ),
                    Some(Part::Status)
                );
            }
        }
    }

    #[test]
    fn drag_slots_and_group_edges_scale_and_scroll() {
        for size in [24.0, 32.0, 40.0] {
            for dpi in [96.0, 144.0, 192.0] {
                let scale = layout_scale(size);
                let layout = AppLayout {
                    count: 4,
                    pinned: 2,
                    edge: Edge::Bottom,
                };
                let target = |x: f32| layout.drop_target(x * dpi / 96.0 / (dpi / 96.0), scale, 3, 5).unwrap();
                assert_eq!(target(-100.0), DropTarget { index: 3, pinned: true });
                for index in 1..=4 {
                    let x = layout.left(index, scale) + slot(scale) / 2.0;
                    assert_eq!(
                        target(x),
                        DropTarget {
                            index: index - 1 + 3,
                            pinned: index <= 2
                        }
                    );
                }
                let boundary = layout.left(3, scale) - separator_width(scale) / 2.0;
                assert_eq!(target(boundary - 0.1), DropTarget { index: 5, pinned: true });
                assert!(!target(boundary).pinned);
                assert_eq!(
                    target(10000.0),
                    DropTarget {
                        index: 6,
                        pinned: false
                    }
                );
                let empty = AppLayout {
                    count: 0,
                    pinned: 0,
                    edge: Edge::Bottom,
                };
                assert_eq!(empty.slot_at(10.0, scale), None);
                let all = AppLayout {
                    count: 2,
                    pinned: 2,
                    edge: Edge::Bottom,
                };
                let end = all.left(2, scale) + slot(scale);
                assert!(all.drop_target(end - 0.1, scale, 0, 2).unwrap().pinned);
                assert!(!all.drop_target(end, scale, 0, 2).unwrap().pinned);
                let none = AppLayout {
                    count: 2,
                    pinned: 0,
                    edge: Edge::Bottom,
                };
                let start = none.left(1, scale) + slot(scale) / 2.0;
                assert!(none.drop_target(start - 0.1, scale, 0, 0).unwrap().pinned);
                assert!(!none.drop_target(start, scale, 0, 0).unwrap().pinned);
                assert!(!none.drop_target(100.0, scale, 4, 2).unwrap().pinned);
            }
        }
    }

    #[test]
    fn drops_pin_unpin_and_keep_group_order() {
        let mut apps = vec!["a", "b", "c", "d"];
        let pins = move_app(&mut apps, 3, DropTarget { index: 2, pinned: true }, 2);
        assert_eq!((apps.clone(), pins), (vec!["a", "b", "d", "c"], 3));
        let pins = move_app(
            &mut apps,
            0,
            DropTarget {
                index: 3,
                pinned: false,
            },
            pins,
        );
        assert_eq!((apps.clone(), pins), (vec!["b", "d", "c", "a"], 2));
        let pins = move_app(&mut apps, 1, DropTarget { index: 0, pinned: true }, pins);
        assert_eq!((apps.clone(), pins), (vec!["d", "b", "c", "a"], 2));
        let pins = move_app(
            &mut apps,
            3,
            DropTarget {
                index: 2,
                pinned: false,
            },
            pins,
        );
        assert_eq!((apps.clone(), pins), (vec!["d", "b", "a", "c"], 2));
        // A z-order refresh retains the dragged running order and saved pins.
        let refreshed = stable_order(&apps, vec!["c", "b", "a"], |a, b| a == b);
        assert_eq!(pinned_first(["d", "b"], refreshed, |a, b| a == b), ["d", "b", "a", "c"]);
        let mut closed = vec!["closed", "running"];
        let pins = move_app(
            &mut closed,
            0,
            DropTarget {
                index: 1,
                pinned: false,
            },
            1,
        );
        closed.retain(|app| *app != "closed");
        assert_eq!(pinned_first([], closed, |a, b| a == b), ["running"]);
        assert_eq!(pins, 0);
        let mut apps = vec![1, 2];
        move_item(&mut apps, 5, 0);
        move_item(&mut apps, 0, 5);
        assert_eq!(apps, [1, 2]);
    }

    #[test]
    fn pins_precede_running_apps_without_duplicates() {
        assert_eq!(
            pinned_first(["c", "a", "closed"], vec!["b", "a", "c", "d"], |a, b| a == b),
            ["c", "a", "closed", "b", "d"]
        );
        assert_eq!(pinned_first([], vec!["b", "a"], |a, b| a == b), ["b", "a"]);
    }

    #[test]
    fn pin_divider_geometry_and_hits_agree() {
        for scale in [0.75, 1.0, 1.25, 1.5, 2.0] {
            for (count, pinned) in [(0, 0), (3, 0), (3, 3), (3, 1), (3, 2)] {
                let layout = AppLayout {
                    count,
                    pinned,
                    edge: Edge::Bottom,
                };
                assert_eq!(layout.divider(), pinned > 0 && pinned < count);
                for i in 0..=count {
                    let x = layout.left(i, scale);
                    assert_eq!(layout.hit(x, 0.0, scale), Some(i));
                    assert_eq!(layout.hit(x + slot(scale) - 0.5, height(scale) - 0.5, scale), Some(i));
                    assert_eq!(layout.hit(x, height(scale), scale), None);
                }
                if layout.divider() {
                    let gap = layout.left(pinned, scale) + layout.step(scale);
                    assert_eq!(layout.hit(gap, 10.0, scale), None);
                    assert_eq!(layout.hit(gap + separator_width(scale) - 0.1, 10.0, scale), None);
                }
            }
        }
    }

    #[test]
    fn window_list_fits_whole_rows_with_padding_at_each_scale() {
        for (scale, padding, available, expected) in [
            (1., 0., -10, 0),
            (1., 0., 0, 0),
            (1., 3., 6, 0),
            (1., 3., 27, 0),
            (1., 3., 28, 1),
            (1., 3., 29, 1),
            (1.25, 3., 62, 1),
            (1.25, 3., 63, 2),
            (1.25, 3., 64, 2),
            (1.5, 8., 89, 1),
            (1.5, 8., 90, 2),
            (1.5, 8., 91, 2),
            (1.75, 0., 76, 1),
            (1.75, 0., 77, 2),
            (1.75, 0., 78, 2),
            (2., 3., 451, 9),
            (2., 3., 452, 10),
            (2., 3., 453, 10),
        ] {
            assert_eq!(window_list_rows(available, scale, padding), expected);
        }
    }

    #[test]
    fn preview_fit_preserves_portrait_landscape_and_empty_sources() {
        assert_eq!(preview_fit(1920, 1080, 200, 112), (199, 112));
        assert_eq!(preview_fit(100, 200, 200, 112), (56, 112));
        assert_eq!(preview_fit(100, 100, 200, 112), (112, 112));
        assert_eq!(preview_fit(0, 100, 200, 112), (0, 0));
        assert_eq!(preview_fit(100, 100, 0, 112), (0, 0));
    }

    #[test]
    fn preview_geometry_and_close_hits() {
        let widths = [144.0, 260.0];
        let grid = thumbnail_grid(&widths, false, f32::MAX);
        assert_eq!(thumbnail_hit(6.0, 6.0, &grid, 2, 1.0), Some(0));
        assert_eq!(thumbnail_hit(150.0, 6.0, &grid, 2, 1.0), None);
        assert_eq!(thumbnail_hit(156.0, 6.0, &grid, 2, 1.0), Some(1));
        assert_eq!(thumbnail_hit(416.0, 6.0, &grid, 2, 1.0), None);
        assert_eq!(thumbnail_hit(6.0, 0.0, &grid, 2, 1.0), None);
        assert!(thumbnail_close_hit(149.0, 7.0, &grid, 2, 0, 1.0));
        assert!(!thumbnail_close_hit(149.0, 40.0, &grid, 2, 0, 1.0));
        // One row is as wide and tall as the single row was before.
        assert_eq!(grid.width, 144.0 + 260.0 + 3.0 * THUMB_PAD);
        assert_eq!(grid.height, THUMB_TILE_H + 2.0 * THUMB_PAD);
        assert_eq!(thumbnail_tile_width(0, 0), 200.0);
        assert_eq!(thumbnail_tile_width(100, 900), THUMB_MIN_W);
        assert_eq!(thumbnail_tile_width(900, 100), THUMB_MAX_W);
        assert_eq!(thumbnail_tile_width(0, 100), THUMB_DEFAULT_W);
        assert_eq!(thumbnail_tile_width(100, 0), THUMB_DEFAULT_W);
        assert_eq!(thumbnail_tile_width(1600, 900), 212.0);
    }

    #[test]
    fn preview_pixels_agree_with_tile_close_and_image_bounds() {
        // Real aspect ratios produce fractional widths even before DPI scaling.
        let widths = [thumbnail_tile_width(1366, 768), thumbnail_tile_width(1024, 768)];
        // Both on one row, and each on its own row.
        for grid in [
            thumbnail_grid(&widths, false, f32::MAX),
            thumbnail_grid(&widths, false, 1.0),
        ] {
            preview_pixels_agree_in(&grid, &widths);
        }
    }

    fn preview_pixels_agree_in(grid: &ThumbGrid, widths: &[f32]) {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for column in 0..widths.len() {
                let tile = thumbnail_rect(grid, column, scale);
                let image = thumbnail_preview_rect(grid, column, scale);
                let close = thumbnail_close_rect(grid, column, scale);
                for edges in [tile, image, close] {
                    for edge in edges {
                        assert!((edge * scale - (edge * scale).round()).abs() < 0.001);
                    }
                }
                let [left, top, right, bottom] = tile.map(|edge| (edge * scale).round() as i32);
                let [cl, ct, cr, cb] = close.map(|edge| (edge * scale).round() as i32);
                // Compare every physical pixel across the title, including its boundaries.
                for x in left - 1..=right {
                    for y in [top - 1, top, cb - 1, cb, bottom - 1, bottom] {
                        let x_dip = x as f32 / scale;
                        let y_dip = y as f32 / scale;
                        assert_eq!(
                            thumbnail_hit(x_dip, y_dip, grid, widths.len(), scale) == Some(column),
                            (left..right).contains(&x) && (top..bottom).contains(&y)
                        );
                        assert_eq!(
                            thumbnail_close_hit(x_dip, y_dip, grid, widths.len(), column, scale),
                            (cl..cr).contains(&x) && (ct..cb).contains(&y)
                        );
                    }
                }
                let [il, it, ir, ib] = image.map(|edge| (edge * scale).round() as i32);
                assert!(il >= left && ir <= right && it >= top && ib <= bottom);
                assert!(il < ir && it < ib);
            }
        }
    }

    #[test]
    fn overflow_has_no_tile_or_close_action() {
        let widths = [THUMB_MIN_W, THUMB_MAX_W];
        for scale in [1.0, 1.25, 1.5] {
            // Room for one row only, as wide as a tile and the overflow tile.
            let (width, height) = thumbnail_size(&thumbnail_grid(&widths[..1], true, f32::MAX), scale);
            let (count, grid) = thumbnail_fit(&widths, width, height, scale).unwrap();
            assert_eq!((count, grid.rects.len()), (1, 2));
            let [left, top, right, bottom] = thumbnail_rect(&grid, count, scale);
            assert!((right * scale).round() as i32 <= width);
            let (x, y) = ((left + right) / 2.0, (top + bottom) / 2.0);
            assert_eq!(thumbnail_hit(x, y, &grid, count, scale), None);
            assert!(!thumbnail_close_hit(right - 1.0, top + 1.0, &grid, count, count, scale));
            assert_eq!(thumbnail_fit(&widths, width - 1, height, scale), None);
        }
        assert_eq!(thumbnail_fit(&[], 1000, 1000, 1.0), None);
        assert!(!thumbnail_close_hit(0.0, 0.0, &ThumbGrid::default(), 0, 0, 1.0));
    }

    #[test]
    fn previews_wrap_into_rows_before_they_overflow() {
        let widths = [212.0; 7];
        let row = |n: usize| n as f32 * 212.0 + (n + 1) as f32 * THUMB_PAD;
        let tall = |rows: usize| rows as f32 * (THUMB_TILE_H + THUMB_PAD) + THUMB_PAD;
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let px = |dip: f32| (dip * scale).ceil() as i32;
            // Three fit across and three rows fit: all seven show, wrapped.
            let (count, grid) = thumbnail_fit(&widths, px(row(3)), px(tall(3)), scale).unwrap();
            assert_eq!(count, 7);
            assert_eq!((grid.width, grid.height), (row(3), tall(3)));
            let tops: Vec<f32> = grid.rects.iter().map(|r| r[1]).collect();
            assert_eq!(tops[..3], [THUMB_PAD; 3]);
            assert_eq!(tops[3], THUMB_PAD + THUMB_TILE_H + THUMB_PAD);
            assert_eq!(grid.rects[3][0], THUMB_PAD);
            // Two rows: five windows and "+2 more" in the sixth place.
            let (count, grid) = thumbnail_fit(&widths, px(row(3)), px(tall(2)), scale).unwrap();
            assert_eq!((count, grid.rects.len()), (5, 6));
            assert_eq!(grid.rects[5][2] - grid.rects[5][0], THUMB_MORE_W);
            // Room for one row is today's single row with overflow.
            let (count, _) = thumbnail_fit(&widths, px(row(3)), px(tall(1)), scale).unwrap();
            assert_eq!(count, 2);
            // Too short for a single row: none.
            assert_eq!(thumbnail_fit(&widths, px(row(3)), px(tall(1)) - 1, scale), None);
        }
    }

    #[test]
    fn titles_fill_a_column_then_balanced_columns() {
        // 10 titles fit one column.
        assert_eq!(list_grid(10, 40, 100, 1000), ListGrid { rows: 10, columns: 1 });
        // 45 with 40 to a column: two columns of 23.
        let grid = list_grid(45, 40, 100, 1000);
        assert_eq!(grid, ListGrid { rows: 23, columns: 2 });
        assert_eq!(grid.cell(0), (0, 0));
        assert_eq!(grid.cell(22), (0, 22));
        assert_eq!(grid.cell(23), (1, 0));
        assert_eq!(grid.index(1, 0), Some(23));
        assert_eq!(grid.index(2, 0), None);
        assert_eq!(grid.index(0, 23), None);
        // Only two columns fit across: 100 titles fill 2 × 40, the rest overflow.
        let grid = list_grid(100, 40, 100, 250);
        assert_eq!((grid, grid.cells()), (ListGrid { rows: 40, columns: 2 }, 80));
        // A column wider than the room still shows one.
        assert_eq!(list_grid(5, 40, 300, 100), ListGrid { rows: 5, columns: 1 });
        assert_eq!(list_grid(5, 0, 100, 1000).cells(), 0);
        assert_eq!(list_grid(0, 40, 100, 1000).cells(), 0);
    }

    #[test]
    fn window_order_survives_focus_close_and_new_instances() {
        let initial = stable_order(&[10, 20], vec![20, 10, 30], |a, b| a == b);
        assert_eq!(initial, [10, 20, 30]);
        let closed = stable_order(&initial, vec![30, 10], |a, b| a == b);
        assert_eq!(closed, [10, 30]);
        assert_eq!(stable_order(&closed, vec![20, 30, 10], |a, b| a == b), [10, 30, 20]);
    }

    #[test]
    fn number_shortcuts_cycle_through_windows_and_stop_at_a_single_window() {
        let mut focus = [0, 3, 2, 1];
        let mut foreground = 1;
        for (sequence, expected) in [3, 2, 1].into_iter().enumerate() {
            let next = next_window(&[foreground, 2, 3, 1], foreground, |hwnd| focus[hwnd as usize]);
            assert_eq!(next, Some(expected));
            focus[expected as usize] = (sequence + 4) as u64;
            foreground = expected;
        }
        assert_eq!(next_window(&[1], 1, |_| 0), None);
    }

    #[test]
    fn preferred_window_follows_recent_focus_and_falls_back_to_z_order() {
        assert_eq!(preferred_window(&[], |_| 0), None);
        // Before any focus change, the frontmost window in z-order wins, even
        // when preview columns keep first-seen order [10, 20, 30].
        assert_eq!(preferred_window(&[30, 20, 10], |_| 0), Some(30));
        // Minimizing window 20 sends it behind 30 and 10 in z-order; its
        // recent focus still restores 20 on the next click.
        let seq = |hwnd| match hwnd {
            10 => 2,
            20 => 9,
            30 => 5,
            _ => 0,
        };
        assert_eq!(preferred_window(&[30, 10, 20], seq), Some(20));
        // Once 20 closes, the next most recently focused window comes forward.
        assert_eq!(preferred_window(&[10, 30], seq), Some(30));
        // Minimize-all runs back-to-front and finishes with the preferred window.
        assert_eq!(minimize_all_order(&[30, 10, 20], seq), [10, 30, 20]);
        assert_eq!(minimize_all_order(&[30, 20, 10], |_| 0), [10, 20, 30]);
        assert!(minimize_all_order(&[], |_| 0).is_empty());
    }

    #[test]
    fn variable_previews_and_overflow_fit_at_each_dpi() {
        let widths = [144.0, 212.0, 260.0];
        let width = |n: usize, more: bool| thumbnail_grid(&widths[..n], more, f32::MAX);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            // With room for one row only, the old single-row rules hold.
            let (full, height) = thumbnail_size(&width(3, false), scale);
            let count = |w: i32| thumbnail_fit(&widths, w, height, scale).map_or(0, |(n, _)| n);
            assert_eq!(count(full), 3);
            assert_eq!(count(full - 1), 2);
            let (overflow, _) = thumbnail_size(&width(1, true), scale);
            assert_eq!(count(overflow), 1);
            assert!(overflow < thumbnail_size(&width(2, false), scale).0);
            assert_eq!(count(0), 0);
        }
    }

    #[test]
    fn window_list_modes_follow_the_selected_policy() {
        assert!(show_window_list(WindowListMode::Always, 1));
        assert!(show_window_list(WindowListMode::Always, 3));
        assert!(!show_window_list(WindowListMode::Multiple, 1));
        assert!(show_window_list(WindowListMode::Multiple, 2));
        assert!(show_window_list(WindowListMode::Thumbnails, 1));
        assert!(show_window_list(WindowListMode::Thumbnails, 2));
        assert!(!show_window_list(WindowListMode::Thumbnails, 0));
        assert!(!show_window_list(WindowListMode::Off, 1));
        assert!(!show_window_list(WindowListMode::Off, 2));
        assert!(!show_window_list(WindowListMode::Always, 0));
    }

    #[test]
    fn hidden_search_button_takes_no_space_and_no_hit() {
        let row = |launcher| RowLayout {
            launcher,
            button_width: None,
            icon_only: 0,
            percent_width: 28.0,
            edge: Edge::Bottom,
            status: StatusPlacement::default(),
            apps: AppLayout {
                count: 2,
                pinned: 0,
                edge: Edge::Bottom,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            shown: None,
        };
        let (shown, hidden) = (row(true), row(false));
        assert_eq!(shown.section_left(Section::Launcher, 1.0), Some(pad(1.0)));
        assert_eq!(hidden.section_left(Section::Launcher, 1.0), None);
        assert_eq!(hidden.left(1, 1.0), pad(1.0));
        assert!(hidden.width(1.0) < shown.width(1.0));
        assert_eq!(shown.hit(pad(1.0) + 1.0, 10.0, 1.0), Some(0));
        assert_eq!(hidden.hit(pad(1.0) + 1.0, 10.0, 1.0), Some(1));
    }

    #[test]
    fn app_icon_pixel_size_scales_with_dpi() {
        assert_eq!(icon_pixels(96, 24.0), 24);
        assert_eq!(icon_pixels(144, DEFAULT_APP_ICON_SIZE), 48);
        assert_eq!(icon_pixels(192, MAX_APP_ICON_SIZE), 80);
    }
    #[test]
    fn dock_geometry_scales_with_app_icon_size() {
        let small = layout_scale(MIN_APP_ICON_SIZE);
        let normal = layout_scale(DEFAULT_APP_ICON_SIZE);
        let large = layout_scale(MAX_APP_ICON_SIZE);
        assert_eq!((small, normal, large), (0.75, 1.0, 1.25));
        assert_eq!(height(small), 42.0);
        assert_eq!(slot(small), 33.0);
        assert_eq!(height(large), 70.0);
        assert_eq!(slot(large), 55.0);

        for edge in [Edge::Bottom, Edge::Left, Edge::Right] {
            for scale in [small, normal, large] {
                let row = RowLayout {
                    launcher: true,
                    button_width: None,
                    icon_only: 0,
                    percent_width: 28.0,
                    edge,
                    status: StatusPlacement::default(),
                    apps: AppLayout {
                        count: 2,
                        pinned: 1,
                        edge,
                    },
                    order: &DEFAULT_ORDER,
                    plugins: &[],
                    plugin_budget: f32::INFINITY,
                    tray: None,
                    shown: None,
                };
                assert_eq!(row.width(scale), row.width(1.0) * scale);
                let first = row.left(1, scale);
                let second = row.left(2, scale);
                let pitch = if edge.vertical() { 61.0 } else { 49.0 };
                assert_eq!(second - first, pitch * scale);
                assert_eq!(row.app_exit_left(4.0, 3, scale), second);
                let cross = row.cross(scale) / 2.0;
                let half_step = row.apps.step(scale) / 2.0;
                assert_eq!(row.hit(first + half_step, cross, scale), Some(1));
                assert_eq!(row.hit(second + half_step, cross, scale), Some(2));
                assert_eq!(row.hit(second - separator_width(scale) / 2.0, cross, scale), None);
            }
        }
    }

    #[test]
    fn scaled_slot_edges_match_hit_targets() {
        let apps = AppLayout {
            count: 8,
            pinned: 0,
            edge: Edge::Bottom,
        };
        for (size, first, second, bottom) in [
            (24., 3.75, 36.75, 42.),
            (28., 4.375, 42.875, 49.),
            (32., 5., 49., 56.),
            (36., 5.625, 55.125, 63.),
            (40., 6.25, 61.25, 70.),
        ] {
            let scale = layout_scale(size);
            assert_eq!(apps.left(0, scale), first);
            assert_eq!(apps.left(1, scale), second);
            assert_eq!(height(scale), bottom);
            assert_eq!(apps.hit(first, 0., scale), Some(0));
            assert_eq!(apps.hit(second - 0.5, bottom - 0.5, scale), Some(0));
            assert_eq!(apps.hit(second, 0., scale), Some(1));
            assert_eq!(apps.hit(first - 0.5, 10., scale), None);
            assert_eq!(apps.hit(first, bottom, scale), None);
        }
    }

    #[test]
    fn a_slide_turned_around_keeps_its_speed() {
        for (from, to) in [(1.0, 0.0), (0.0, 1.0)] {
            for turned in [0.1, 0.3, 0.6] {
                let at = |t| slide_value(from, to, t, 0.0);
                let speed = (at(turned + 0.01) - at(turned)) / 0.01;
                let back = |t| slide_value(at(turned), from, t, speed);
                assert_eq!(back(0.0), at(turned));
                assert_eq!(back(1.0), from);
                // It goes on a little the way it was going.
                assert_eq!((back(0.01) - back(0.0)).signum(), speed.signum(), "{from} {turned}");
            }
        }
    }

    #[test]
    fn slide_endpoints_and_reversal_are_continuous() {
        assert_eq!(slide_value(1.0, 0.0, 0.0, 0.0), 1.0);
        assert_eq!(slide_value(1.0, 0.0, 1.0, 0.0), 0.0);
        let midway = slide_value(0.0, 1.0, 0.4, 0.0);
        assert_eq!(slide_value(midway, 0.0, 0.0, 0.0), midway);
        assert!(slide_value(midway, 0.0, 0.1, 0.0) < midway);
        assert_eq!(slide_value(0.0, 1.0, 2.0, 0.0), 1.0);
        // A reversed slide starts anywhere, and still ends exactly at rest.
        for i in 0..=1000 {
            let from = i as f32 / 1000.0;
            for to in [0.0, 1.0] {
                assert_eq!(slide_value(from, to, 1.0, 0.0), to);
                assert_eq!(slide_value(from, to, 1.3, 0.0), to);
            }
        }
    }

    #[test]
    fn slide_in_and_out_never_pass_their_ends() {
        let mut last = 1.0;
        for i in 0..=100 {
            let value = slide_value(1.0, 0.0, i as f32 / 100.0, 0.0);
            assert!((0.0..=last).contains(&value), "{value}");
            last = value;
        }
        // Showing still covers most of the way in the first half.
        assert!(slide_value(1.0, 0.0, 0.5, 0.0) < 0.07);
        let out_midpoint = slide_value(0.0, 1.0, 0.65, 0.0);
        assert!((0.0..=1.0).contains(&out_midpoint));
    }
    #[test]
    fn stable_order_keeps_first_seen_positions() {
        let previous = vec!["a", "b", "c"];
        // Focusing c makes it first in z-order; it must stay third.
        let current = vec!["c", "a", "d", "b"];
        assert_eq!(stable_order(&previous, current, |a, b| a == b), ["a", "b", "c", "d"]);
        // Closed apps drop out and leaving ones keep their relative order.
        assert_eq!(stable_order(&["a", "b"], vec!["b", "c"], |a, b| a == b), ["b", "c"]);
    }
    #[test]
    fn matches_full_paths_and_store_ids() {
        let apps = vec![
            AppEntry {
                shortcut: None,
                location: None,
                aliases: Vec::new(),
                id: "{folder}\\a.exe".into(),
                path: Some(r"C:\Apps\a.exe".into()),
                name: "A".into(),
            },
            AppEntry {
                shortcut: None,
                location: None,
                aliases: Vec::new(),
                id: "Package!App".into(),
                path: None,
                name: "Store".into(),
            },
        ];
        assert_eq!(match_app(&apps, r"\\?\C:\APPS\A.EXE", None).unwrap().name, "A");
        assert!(match_app(&apps, r"D:\Other\a.exe", None).is_none());
        assert_eq!(
            match_app(&apps, r"C:\Windows\ApplicationFrameHost.exe", Some("package!app"))
                .unwrap()
                .name,
            "Store"
        );
        assert!(match_app(&apps, "", None).is_none());
    }
    #[test]
    fn shortcut_pins_group_windows_by_app_id_or_first_matching_target() {
        let exe = r"C:\Apps\XYplorer.exe";
        let work = r"C:\Pins\Work.lnk";
        let home = r"C:\Pins\Home.lnk";
        let store = "Package_123!App";
        let link = |id: &str, target: Option<&str>, app_id: Option<&str>| AppEntry {
            id: id.into(),
            name: id.into(),
            path: Some(id.into()),
            aliases: Vec::new(),
            location: None,
            shortcut: Some(crate::launch::ShortcutIdentity {
                target: target.map(str::to_owned),
                app_id: app_id.map(str::to_owned),
            }),
        };
        let mut pins = [
            link(work, Some(exe), None),
            link(home, Some(exe), None),
            link(r"C:\Pins\Store.lnk", None, Some(store)),
        ];
        assert_eq!(match_app(&pins, exe, None).unwrap().id, work);
        pins.swap(0, 1);
        assert_eq!(match_app(&pins, exe, None).unwrap().id, home);
        pins[1].shortcut.as_mut().unwrap().app_id = Some("XYplorer.Work".into());
        assert_eq!(match_app(&pins, exe, Some("XYplorer.Work")).unwrap().id, work);
        assert_eq!(match_app(&pins, exe, Some("XYplorer.Other")).unwrap().id, home);
        assert!(match_app(&pins, r"D:\Other\XYplorer.exe", None).is_none());
        let frame = r"C:\Windows\ApplicationFrameHost.exe";
        assert_eq!(match_app(&pins, frame, Some(store)).unwrap().id, r"C:\Pins\Store.lnk");
        assert!(match_app(&pins, frame, Some("Package_123!Other")).is_none());
    }

    #[test]
    fn matches_store_apps_by_package_folder() {
        let terminal = r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.24.12741.0_x64__8wekyb3d8bbwe\WindowsTerminal.exe";
        assert_eq!(
            package_family(terminal).as_deref(),
            Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe")
        );
        assert_eq!(package_family(r"C:\Windows\System32\cmd.exe"), None);
        assert_eq!(package_family(r"C:\Program Files\WindowsApps\NoPublisher\a.exe"), None);
        let apps = vec![
            AppEntry {
                shortcut: None,
                location: None,
                aliases: Vec::new(),
                id: r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\cmd.exe".into(),
                path: Some(r"C:\Windows\System32\cmd.exe".into()),
                name: "Command Prompt".into(),
            },
            AppEntry {
                shortcut: None,
                location: None,
                aliases: Vec::new(),
                id: "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".into(),
                path: None,
                name: "Terminal".into(),
            },
        ];
        // Terminal's windows report no AppUserModelID; its folder still finds it.
        assert_eq!(match_app(&apps, terminal, None).unwrap().name, "Terminal");
        // A window with an ID of its own is never matched by folder.
        assert!(match_app(&apps, terminal, Some("Some.Other!App")).is_none());
    }
    #[test]
    fn a_package_with_several_apps_matches_only_by_id() {
        let python = |app: &str| AppEntry {
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            id: format!("PythonSoftwareFoundation.Python.3.13_qbz5n2kfra8p0!{app}"),
            path: None,
            name: app.into(),
        };
        let apps = vec![python("Python"), python("Idle")];
        let exe = r"C:\Program Files\WindowsApps\PythonSoftwareFoundation.Python.3.13_3.13.2544.0_x64__qbz5n2kfra8p0\pythonw3.13.exe";
        // The folder cannot tell IDLE from Python, so it does not pick one.
        assert!(match_app(&apps, exe, None).is_none());
        assert!(package_app(&apps, "PythonSoftwareFoundation.Python.3.13_qbz5n2kfra8p0").is_none());
        // The process's ID names the app exactly.
        let idle = "PythonSoftwareFoundation.Python.3.13_qbz5n2kfra8p0!Idle";
        assert_eq!(match_app(&apps, exe, Some(idle)).unwrap().name, "Idle");
    }
    #[test]
    fn an_aumid_pin_keeps_its_hidden_app_identity() {
        let path = r"C:\Program Files\WindowsApps\Package_1.0_x64__publisher\app.exe";
        let mut pins = vec![AppEntry {
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            id: "Package_publisher!Hidden".into(),
            path: Some(path.into()),
            name: "Hidden app".into(),
        }];
        let apps = vec![AppEntry {
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            id: "Package_publisher!Visible".into(),
            path: None,
            name: "Visible app".into(),
        }];
        assert!(!migrate_packaged_pins(&mut pins, &apps));
        assert_eq!(pins[0].id, "Package_publisher!Hidden");
        assert_eq!(pins[0].path.as_deref(), Some(path));
    }

    #[test]
    fn old_pins_into_a_package_folder_move_to_the_app_id() {
        let terminal = r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.24.12741.0_x64__8wekyb3d8bbwe\WindowsTerminal.exe";
        let notepad = AppEntry {
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            id: r"C:\Windows\notepad.exe".into(),
            path: Some(r"C:\Windows\notepad.exe".into()),
            name: "Notepad".into(),
        };
        let apps = vec![AppEntry {
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            id: "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".into(),
            path: None,
            name: "Terminal".into(),
        }];
        let old = AppEntry {
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            id: terminal.into(),
            path: Some(terminal.into()),
            name: "WindowsTerminal".into(),
        };
        let mut pins = vec![old.clone(), notepad.clone(), old.clone()];
        assert!(migrate_packaged_pins(&mut pins, &apps));
        assert_eq!(pins.len(), 2);
        assert_eq!(pins[0].id, "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App");
        assert_eq!((pins[0].path.as_deref(), pins[0].name.as_str()), (None, "Terminal"));
        assert_eq!(pins[1].id, notepad.id);
        // Nothing left to move, and an app missing from the index keeps its pin.
        assert!(!migrate_packaged_pins(&mut pins, &apps));
        let mut pins = vec![old];
        assert!(!migrate_packaged_pins(&mut pins, &[]));
        assert_eq!(pins[0].name, "WindowsTerminal");
    }
    #[test]
    fn wheel_steps_volume_by_two_percent_within_range() {
        assert_eq!(wheel_volume(50, 120), (52, 0));
        assert_eq!(wheel_volume(50, -360), (44, 0));
        assert_eq!(wheel_volume(99, 120), (100, 0));
        assert_eq!(wheel_volume(1, -120), (0, 0));
        // Precision touchpads send fractions of a notch, which add up.
        assert_eq!(wheel_volume(50, 40), (50, 40));
        assert_eq!(wheel_volume(50, 40 + 40), (51, 20));
        assert_eq!(wheel_volume(50, -70), (49, -10));
    }
    #[test]
    fn wheel_scrolls_the_apps_one_a_notch() {
        // Down brings in the next app, up the one before, within the ends.
        assert_eq!(wheel_scroll(2, 5, -120), (3, 0));
        assert_eq!(wheel_scroll(2, 5, 120), (1, 0));
        assert_eq!(wheel_scroll(5, 5, -120), (5, 0));
        assert_eq!(wheel_scroll(0, 5, 120), (0, 0));
        assert_eq!(wheel_scroll(2, 5, -480), (5, 0));
        // Precision touchpads send fractions of a notch, which add up.
        assert_eq!(wheel_scroll(2, 5, -50), (2, -50));
        assert_eq!(wheel_scroll(2, 5, -50 - 50 - 50), (3, -30));
        assert_eq!(wheel_scroll(2, 5, 90 + 40), (1, 10));
    }
    #[test]
    fn wheel_switches_one_desktop_a_notch() {
        // Down and touchpad swipes right go to the desktop on the right.
        assert_eq!(wheel_desktop(0, -120), (Some(true), 0));
        assert_eq!(wheel_desktop(0, 120), (Some(false), 0));
        // A fast flick still switches only once.
        assert_eq!(wheel_desktop(0, -480), (Some(true), 0));
        // Precision touchpads send fractions of a notch, which add up.
        assert_eq!(wheel_desktop(0, -50), (None, -50));
        assert_eq!(wheel_desktop(-100, -50), (Some(true), 0));
        // Turning back starts over.
        assert_eq!(wheel_desktop(-100, 30), (None, 30));
    }
    #[test]
    fn a_part_names_the_section_it_sits_in() {
        assert_eq!(Part::Chevron.section(), Section::Tray);
        assert_eq!(Part::Tray(2).section(), Section::Tray);
        assert_eq!(Part::Status.section(), Section::Status);
        assert_eq!(Part::Icon(StatusItem::Wifi).section(), Section::Icon(StatusItem::Wifi));
        assert_eq!(Part::Clock.section(), Section::Clock);
        let id = crate::plugins::SectionKey::parse("plugin:notes@wisp/main").unwrap();
        assert_eq!(Part::Plugin(id, 1).section(), Section::Plugin(id));
    }

    #[test]
    fn an_app_drag_groups_only_after_crossing_a_neighbour() {
        let order = [Section::Apps, Section::Clock];
        let row = RowLayout {
            launcher: false,
            button_width: None,
            icon_only: 0,
            percent_width: 28.0,
            edge: Edge::Bottom,
            status: StatusPlacement::default(),
            apps: AppLayout {
                count: 6,
                pinned: 0,
                edge: Edge::Bottom,
            },
            order: &order,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            shown: None,
        };
        let span = |section| {
            let (_, left, width) = row.sections(1.0).find(|&(item, _, _)| item == section).unwrap();
            (left, width)
        };
        let (apps_left, apps_width) = span(Section::Apps);
        let (clock_left, clock_width) = span(Section::Clock);
        let middle = apps_left + apps_width / 2.0;
        assert_eq!(row.app_drag(middle, 1.0, false), AppDrag::Reorder);
        // A carried section lands under the pointer and stays carried.
        assert_eq!(row.app_drag(middle, 1.0, true), AppDrag::Group);

        // Past the apps edge but short of the clock's centre: no move yet.
        let edge = apps_left + apps_width + 0.1;
        assert_eq!(row.app_drag(edge, 1.0, false), AppDrag::Reorder);
        // A grouped drag keeps its group.
        assert_eq!(row.app_drag(edge, 1.0, true), AppDrag::Group);

        let past = clock_left + clock_width / 2.0 + 0.1;
        assert_eq!(row.app_drag(past, 1.0, false), AppDrag::Group);

        // With nothing to move past, an app drag always reorders.
        let alone = [Section::Apps];
        let row = RowLayout { order: &alone, ..row };
        assert_eq!(row.app_drag(past, 1.0, false), AppDrag::Reorder);
    }

    #[test]
    fn tray_sits_between_apps_and_status() {
        let tray: Vec<_> = parts(Some(TrayLayout {
            inline: 2,
            overflow: true,
        }))
        .collect();
        assert_eq!(
            tray,
            [Part::Chevron, Part::Tray(0), Part::Tray(1), Part::Status, Part::Clock]
        );
        let row = RowLayout {
            launcher: true,
            button_width: None,
            icon_only: 0,
            percent_width: 28.0,
            edge: Edge::Bottom,
            status: StatusPlacement::default(),
            apps: AppLayout {
                count: 2,
                pinned: 0,
                edge: Edge::Bottom,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: Some(TrayLayout {
                inline: 2,
                overflow: true,
            }),
            shown: None,
        };
        let chevron = row.part_left(Part::Chevron, 1.0).unwrap();
        assert_eq!(chevron, 147.0);
        assert_eq!(row.part_left(Part::Tray(0), 1.0), Some(169.0));
        assert_eq!(
            row.part_hit(chevron + 1.0, 20.0, tray.iter().copied(), 1.0),
            Some(Part::Chevron)
        );
        assert_eq!(
            row.part_hit(chevron + 1.0, 55.0, tray.iter().copied(), 1.0),
            Some(Part::Chevron)
        );
        assert_eq!(
            row.part_hit(170.0, 55.0, tray.iter().copied(), 1.0),
            Some(Part::Tray(0))
        );
        let status = row.part_left(Part::Status, 1.0).unwrap();
        assert_eq!(status, 228.0);
        assert_eq!(row.part_hit(status - 1.0, 20.0, tray.iter().copied(), 1.0), None);
        assert_eq!(
            row.part_hit(status + 1.0, 55.0, tray.iter().copied(), 1.0),
            Some(Part::Status)
        );
        // Inline icons are capped; hidden icons still need the chevron.
        assert_eq!(
            parts(Some(TrayLayout {
                inline: 9,
                overflow: true
            }))
            .count(),
            8
        );
        assert!(
            parts(Some(TrayLayout {
                inline: 0,
                overflow: true
            }))
            .eq([Part::Chevron, Part::Status, Part::Clock])
        );
    }
    #[test]
    fn tray_without_overflow_has_no_chevron_or_extra_gap() {
        let row = |inline, overflow| RowLayout {
            launcher: false,
            button_width: None,
            icon_only: 0,
            apps: AppLayout {
                count: 0,
                pinned: 0,
                edge: Edge::Bottom,
            },
            order: &DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: Some(TrayLayout { inline, overflow }),
            status: StatusPlacement::default(),
            percent_width: 28.0,
            edge: Edge::Bottom,
            shown: None,
        };
        for (inline, overflow, width, status_left) in [
            (0, false, 135.0, 5.0),
            (0, true, 162.0, 32.0),
            (1, false, 167.0, 37.0),
            (2, false, 194.0, 64.0),
            (5, false, 275.0, 145.0),
            (5, true, 297.0, 167.0),
        ] {
            let row = row(inline, overflow);
            assert_eq!(row.width(1.0), width);
            assert_eq!(row.part_left(Part::Status, 1.0), Some(status_left));
        }
        let empty = row(0, false);
        assert!(parts(empty.tray).eq([Part::Status, Part::Clock]));
        assert_eq!(empty.section_left(Section::Tray, 1.0), None);
        assert_eq!(empty.part_left(Part::Chevron, 1.0), None);
        assert_eq!(empty.part_left(Part::Tray(0), 1.0), None);
        let shown = row(2, false);
        let shown_parts: Vec<_> = parts(shown.tray).collect();
        assert_eq!(shown_parts, [Part::Tray(0), Part::Tray(1), Part::Status, Part::Clock]);
        assert_eq!(shown.part_left(Part::Chevron, 1.0), None);
        assert_eq!(shown.part_left(Part::Tray(0), 1.0), Some(5.0));
        assert_eq!(shown.part_left(Part::Tray(1), 1.0), Some(32.0));
        assert_eq!(
            shown.part_hit(5.0, 20.0, shown_parts.iter().copied(), 1.0),
            Some(Part::Tray(0))
        );
        assert_eq!(
            shown.part_hit(32.0, 20.0, shown_parts.iter().copied(), 1.0),
            Some(Part::Tray(1))
        );
        assert_eq!(shown.part_hit(59.0, 20.0, shown_parts.iter().copied(), 1.0), None);
        assert_eq!(shown.width(1.5), 291.0);
        assert_eq!(shown.part_left(Part::Tray(1), 1.5), Some(48.0));
        assert!(parts(None).eq([Part::Status, Part::Clock]));
        // The row's own list follows where each status item is placed: an
        // empty matrix goes, and an item out on its own comes after the clock.
        let placed = |group, icons| RowLayout {
            status: StatusPlacement { group, icons },
            ..shown
        };
        assert!(shown.parts().eq(shown_parts.iter().copied()));
        assert!(
            placed([true, false, true, true], [false, true, false, false])
                .parts()
                .eq([
                    Part::Tray(0),
                    Part::Tray(1),
                    Part::Status,
                    Part::Clock,
                    Part::Icon(STATUS_ITEMS[1])
                ])
        );
        assert!(
            placed([false; 4], [true; 4])
                .parts()
                .skip(2)
                .eq([Part::Clock].into_iter().chain(STATUS_ITEMS.map(Part::Icon)))
        );
        assert_eq!(placed([false; 4], [false; 4]).parts().next_back(), Some(Part::Clock));
    }
    #[test]
    fn flyout_grid_wraps_at_five() {
        assert_eq!(flyout_size(0), (0., 0.));
        assert_eq!(flyout_size(1), (56., 56.));
        assert_eq!(flyout_size(3), (136., 56.));
        assert_eq!(flyout_size(6), (216., 96.));
        assert_eq!(flyout_cell(6), (48., 48.));
        assert_eq!(flyout_hit(49., 49., 7), Some(6));
        assert_eq!(flyout_hit(49., 49., 6), None);
        assert_eq!(flyout_hit(7., 10., 3), None);
        assert_eq!(flyout_hit(209., 10., 9), None);
    }

    #[test]
    fn the_gap_below_the_dock_scales_and_stays_in_range() {
        assert_eq!(margin(MARGIN, 1.0), 9.0);
        assert_eq!(margin(0.0, 1.25), 0.0);
        assert_eq!(margin(8.0, 0.75), 6.0);
        assert_eq!(margin(100.0, 1.0), MAX_MARGIN);
    }
}

/// The foreground window is fullscreen on this monitor: it covers the whole
/// screen without being maximized, or Windows reports an exclusive D3D or
/// presentation session there. A maximized window can cover the screen when
/// no space is reserved, so it never counts on its own.
pub fn blocks_edge_reveal(
    rect: windows::Win32::Foundation::RECT,
    screen: windows::Win32::Foundation::RECT,
    maximized: bool,
    exclusive: bool,
) -> bool {
    exclusive
        || !maximized
            && rect.left <= screen.left
            && rect.top <= screen.top
            && rect.right >= screen.right
            && rect.bottom >= screen.bottom
}

/// Maximized custom-frame windows may fill the monitor when no space is reserved.
/// Keep a detected fullscreen window fullscreen after its reserved space is released.
pub fn covers_screen(
    rect: windows::Win32::Foundation::RECT,
    screen: windows::Win32::Foundation::RECT,
    work: windows::Win32::Foundation::RECT,
    maximized: bool,
    was_fullscreen: bool,
) -> bool {
    let covers = rect.left <= screen.left
        && rect.top <= screen.top
        && rect.right >= screen.right
        && rect.bottom >= screen.bottom;
    covers && (!maximized || (rect == screen && (work != screen || was_fullscreen)))
}
#[cfg(test)]
mod fullscreen_tests {
    use super::*;
    use windows::Win32::Foundation::RECT;
    const SCREEN: RECT = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };
    #[test]
    fn edge_reveal_blocks_fullscreen_but_not_maximized_windows() {
        assert!(blocks_edge_reveal(SCREEN, SCREEN, false, false));
        let overhang = RECT {
            left: -1930,
            top: -10,
            right: 10,
            bottom: 1090,
        };
        assert!(blocks_edge_reveal(overhang, SCREEN, false, false));
        // With the taskbar hidden and nothing reserved, a maximized window
        // overhangs the whole screen and must still let the dock up.
        assert!(!blocks_edge_reveal(overhang, SCREEN, true, false));
        let work = RECT { bottom: 1040, ..SCREEN };
        assert!(!blocks_edge_reveal(work, SCREEN, false, false));
        assert!(blocks_edge_reveal(work, SCREEN, true, true));
        let half = RECT { left: -960, ..SCREEN };
        assert!(!blocks_edge_reveal(half, SCREEN, false, false));
    }
    #[test]
    fn maximized_custom_frame_in_autohide_is_not_fullscreen() {
        assert!(!covers_screen(SCREEN, SCREEN, SCREEN, true, false));
        let borders = RECT {
            left: -1928,
            top: -8,
            right: 8,
            bottom: 1088,
        };
        assert!(!covers_screen(borders, SCREEN, SCREEN, true, false));
    }
    #[test]
    fn borderless_fullscreen_fills_monitor() {
        assert!(covers_screen(SCREEN, SCREEN, SCREEN, false, false));
        assert!(!covers_screen(
            RECT { bottom: 1000, ..SCREEN },
            SCREEN,
            SCREEN,
            false,
            false
        ));
    }
    #[test]
    fn autohide_work_area_keeps_fullscreen_detection() {
        let work = RECT {
            bottom: SCREEN.bottom - 1,
            ..SCREEN
        };
        assert!(!covers_screen(work, SCREEN, work, true, false));
        assert!(covers_screen(SCREEN, SCREEN, work, false, false));
        assert!(!blocks_edge_reveal(work, SCREEN, true, false));
        assert!(blocks_edge_reveal(SCREEN, SCREEN, false, false));
    }
    #[test]
    fn fullscreen_survives_releasing_reserved_space() {
        let reserved = RECT { bottom: 1000, ..SCREEN };
        let detected = covers_screen(SCREEN, SCREEN, reserved, true, false);
        assert!(detected);
        assert!(covers_screen(SCREEN, SCREEN, SCREEN, true, detected));
        assert!(!covers_screen(reserved, SCREEN, SCREEN, true, detected));
    }
}

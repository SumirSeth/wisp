//! The slide that shows and hides the dock: its progress, where the window
//! sits along the way, and each frame's step.

use super::*;

impl State {
    /// How far through its time a running slide is: 1 or more once it is over.
    fn slide_progress(&self) -> Option<f32> {
        self.slide.map(|start| {
            crate::motion::elapsed_ms(start, self.motion_sample) / (crate::motion::BASE.as_secs_f32() * 1000.0)
        })
    }

    pub(super) fn slide_value(&self) -> f32 {
        self.slide_value_at(self.slide_progress())
    }

    fn slide_value_at(&self, progress: Option<f32>) -> f32 {
        progress.map_or(self.slide_to, |t| {
            logic::slide_value(self.slide_from, self.slide_to, t, self.slide_speed)
        })
    }

    /// How fast the dock is sliding, per whole slide.
    fn speed(&self) -> f32 {
        const STEP: f32 = 0.01;
        self.slide_progress().filter(|&t| t < 1.0).map_or(0.0, |t| {
            (self.slide_value_at(Some(t + STEP)) - self.slide_value_at(Some(t))) / STEP
        })
    }

    pub(super) fn start_slide(&mut self, to: f32) {
        if to > 0.5 {
            self.hide_windows();
        }
        self.pause_glass();
        crate::util::perf::event("slide_begin");
        crate::flicker_log::note(
            crate::flicker_log::Event::Slide,
            [
                (self.slide_value() * 1000.0) as i32,
                (to * 1000.0) as i32,
                i32::from(self.animations_enabled),
                0,
                0,
            ],
        );
        if !self.animations_enabled {
            self.slide = None;
            self.slide_from = to;
            self.slide_to = to;
            self.move_to_slide(to);
            if to >= 1.0 && !self.revealed {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            self.sync_glass_reads();
            return;
        }
        // The one still running is the dock's place and speed to go on from.
        let speed = self.speed();
        self.slide_from = self.slide_value();
        self.slide_to = to;
        self.slide_speed = speed;
        self.slide = Some(self.sample_motion());
        self.request_frame();
    }

    /// Has a hidden dock come in from its edge, however it went out of sight.
    /// True if it was hidden; one on its way out turns back from where it is.
    pub(super) fn slide_from_edge(&mut self) -> bool {
        let hidden = !self.revealed && self.slide.is_none();
        if hidden {
            self.slide_to = 1.0;
        }
        hidden
    }

    pub(super) fn stop_slide(&mut self) {
        self.slide = None;
        self.slide_from = 0.0;
        self.slide_to = 0.0;
    }

    /// The window's corner at slide `value`: 0 at rest, 1 off its edge.
    pub(super) fn slid_origin(&self, value: f32) -> (i32, i32) {
        let offset = self.slide_offset_at(self.cross_px(), value);
        let (left, top) = self.corner();
        match self.edge {
            logic::Edge::Bottom => (left, top + offset),
            logic::Edge::Left => (left - offset, top),
            logic::Edge::Right => (left + offset, top),
        }
    }

    /// Moves the window to its place at slide `value`. Its size and order stay.
    pub(super) fn move_to_slide(&self, value: f32) {
        let (x, y) = self.slid_origin(value);
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    pub(super) fn slide_offset(&self, extent: i32) -> i32 {
        self.slide_offset_at(extent, self.slide_value())
    }

    fn slide_offset_at(&self, extent: i32, value: f32) -> i32 {
        if self.edge.vertical() && !self.slide_off_edge {
            return 0;
        }
        let layout_scale = self.layout_scale();
        ((extent + (logic::margin(self.margin, layout_scale) * self.dpi as f32 / 96.0).round() as i32) as f32 * value)
            .round() as i32
    }

    pub(super) fn step_slide(&mut self) {
        let _span = crate::util::perf::Span::new("slide");
        crate::util::perf::event("slide_frame");
        let tick = Instant::now();
        let elapsed = self.slide.map_or(0.0, |s| s.elapsed().as_secs_f64() * 1000.0);
        // One reading of the clock places the dock and decides whether the
        // slide is over, so the last frame is always the resting place.
        let progress = self.slide_progress();
        // The resting position and both extents are known from `place`.
        self.move_to_slide(self.slide_value_at(progress));
        if progress.is_some_and(|t| t >= 1.0) {
            self.slide = None;
            crate::flicker_log::note(
                crate::flicker_log::Event::SlideEnd,
                [(self.slide_to * 1000.0) as i32, i32::from(self.revealed), 0, 0, 0],
            );
            if !self.revealed {
                self.fullscreen_reveal = None;
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            // Once per slide, where the icons came to rest.
            self.publish_rects();
            // Readings asked for while it slid were put off; look again
            // now that it rests, and let the blur behind it catch up.
            self.sync_glass_reads();
        }
        if crate::util::perf::hook_on("WISP_FRAME_TIMING") {
            eprintln!(
                "slide frame timestamp_ms={elapsed:.3} work_ms={:.3} progress={:.4}",
                tick.elapsed().as_secs_f64() * 1000.0,
                progress.unwrap_or(1.0)
            );
        }
    }
}

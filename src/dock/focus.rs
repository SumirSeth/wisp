//! The focus timer: a countdown set by scrolling on the clock, and the
//! clock's card that shows when it ends.

use super::*;

/// A countdown set by scrolling on the clock.
pub(super) struct FocusTimer {
    end: Instant,
    pub(super) total: Duration,
    /// When it ends on the wall clock, for the card.
    ends_at: SYSTEMTIME,
}

thread_local! {
    /// A running timer whose dock went away, for the dock that replaces it.
    /// The dock is made again when it moves between its own window and the
    /// launcher's, which must not cost the user their countdown.
    static CARRIED: Cell<Option<FocusTimer>> = const { Cell::new(None) };
}

impl FocusTimer {
    /// Keeps a running timer for the next dock on this thread.
    pub(super) fn carry(self) {
        CARRIED.set(Some(self));
    }

    /// The timer the last dock left running, unless it has ended since.
    pub(super) fn resume() -> Option<Self> {
        CARRIED.take().filter(|timer| !timer.left().is_zero())
    }

    pub(super) fn left(&self) -> Duration {
        self.end.saturating_duration_since(Instant::now())
    }

    /// Whole seconds left, rounded up, so the last second shows as 00:01.
    pub(super) fn left_secs(&self) -> u64 {
        self.left().as_millis().div_ceil(1000) as u64
    }
}

/// The local wall-clock time `secs` from now.
fn local_time_in(secs: u64) -> SYSTEMTIME {
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime};
    unsafe {
        let now = windows::Win32::System::SystemInformation::GetLocalTime();
        let mut file = FILETIME::default();
        if SystemTimeToFileTime(&now, &mut file).is_err() {
            return now;
        }
        let ticks = ((file.dwHighDateTime as u64) << 32 | file.dwLowDateTime as u64) + secs * 10_000_000;
        let later = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut time = SYSTEMTIME::default();
        if FileTimeToSystemTime(&later, &mut time).is_err() {
            return now;
        }
        time
    }
}

impl State {
    /// Each notch up adds five minutes to the focus timer, each notch down
    /// takes five away; at zero it stops.
    pub(super) fn wheel_focus(&mut self, delta: i32) {
        self.focus_wheel += delta;
        let notches = self.focus_wheel / WHEEL_DELTA as i32;
        if notches == 0 {
            return;
        }
        self.focus_wheel -= notches * WHEEL_DELTA as i32;
        let left = self.focus.as_ref().map_or(0, FocusTimer::left_secs);
        let secs = calendar::step_timer(left, notches);
        match &mut self.focus {
            // Moves the end, so the time done and the line's progress stay.
            Some(focus) if secs > 0 => {
                let left = focus.left();
                let to = Duration::from_secs(secs);
                let done = focus.total.saturating_sub(left);
                focus.end = Instant::now() + to;
                focus.total = done + to;
                focus.ends_at = local_time_in(secs);
                self.arm_focus();
                self.focus_changed();
            }
            _ => self.set_focus(secs),
        }
    }

    pub(super) fn set_focus(&mut self, secs: u64) {
        self.focus_done = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), FOCUS_DONE_TIMER);
        }
        if secs == 0 {
            self.focus = None;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), FOCUS_TIMER);
            }
        } else {
            let total = Duration::from_secs(secs);
            self.focus = Some(FocusTimer {
                end: Instant::now() + total,
                total,
                ends_at: local_time_in(secs),
            });
            self.arm_focus();
        }
        self.focus_changed();
    }

    /// Wakes just after the shown second changes.
    pub(super) fn arm_focus(&self) {
        if let Some(focus) = &self.focus {
            let into_second = (focus.left().as_millis() % 1000) as u32;
            unsafe {
                SetTimer(Some(self.hwnd), FOCUS_TIMER, into_second.max(1) + 5, None);
            }
        }
    }

    pub(super) fn focus_tick(&mut self) {
        match &self.focus {
            Some(focus) if focus.left().is_zero() => {
                self.focus = None;
                self.focus_done = true;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), FOCUS_TIMER);
                    SetTimer(Some(self.hwnd), FOCUS_DONE_TIMER, FOCUS_DONE_MS, None);
                }
                self.focus_changed();
                self.reveal_for_timer();
            }
            Some(_) => {
                self.arm_focus();
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
            }
            None => unsafe {
                let _ = KillTimer(Some(self.hwnd), FOCUS_TIMER);
            },
        }
    }

    /// Slides a hidden dock in to show the ended timer, unless a fullscreen
    /// app is in front. It stays while the clock is lit.
    fn reveal_for_timer(&mut self) {
        if !self.visible || self.suspended || self.revealed || self.locked {
            return;
        }
        let cursor = (self.autohide && self.fixed.is_none()).then(|| cursor_pos().unwrap_or_default());
        if self.attention_blocked_by_fullscreen(cursor) {
            return;
        }
        self.listen(false);
        self.reveal_at = cursor;
        self.reveal();
        self.start_poll(POLL_MS);
    }

    /// Redraws the clock, and its card if it shows.
    fn focus_changed(&mut self) {
        if self.card.is_some() {
            self.show_card();
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// The clock's card: this month, the time in the configured cities, and
    /// when a running timer ends.
    pub(super) fn show_card(&mut self) {
        let Some(anchor) = self.part_rect(logic::Part::Clock) else {
            return;
        };
        let ends_at = self.focus.as_ref().map(|focus| focus.ends_at);
        let card = calendar::card(&self.clock_zones, ends_at);
        let scale = self.scale();
        let (width, height) = render::Renderer::measure_card(&card);
        let (width, height) = ((width * scale).ceil() as i32, (height * scale).ceil() as i32);
        let info = self.window_monitor_info().unwrap_or_default();
        let gap = (6.0 * scale).round() as i32;
        let (x, y) = if self.edge.vertical() {
            self.popup_origin(anchor, width, height, gap, info.rcWork)
        } else {
            let bounds = info.rcMonitor;
            let x = ((anchor.left + anchor.right - width) / 2)
                .min(bounds.right - gap - width)
                .max(bounds.left + gap);
            (x, anchor.top - gap - height)
        };
        if self.card.is_none()
            && let Some(cursor) = cursor_pos()
        {
            self.card_aim.record(cursor, Instant::now(), scale);
        }
        self.card = Some(card);
        show_popup(self.tip, x, y, width, height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timer(left: Duration) -> FocusTimer {
        FocusTimer {
            end: Instant::now() + left,
            total: Duration::from_secs(1800),
            ends_at: SYSTEMTIME::default(),
        }
    }

    #[test]
    fn a_running_timer_carries_over_to_the_next_dock_once() {
        assert!(FocusTimer::resume().is_none());
        let running = timer(Duration::from_secs(600));
        let end = running.end;
        running.carry();
        let resumed = FocusTimer::resume().expect("the timer still runs");
        // The same end and length, so the countdown and its line carry on.
        assert_eq!((resumed.end, resumed.total), (end, Duration::from_secs(1800)));
        assert!(FocusTimer::resume().is_none());
    }

    #[test]
    fn a_timer_that_ended_between_docks_is_dropped() {
        timer(Duration::ZERO).carry();
        assert!(FocusTimer::resume().is_none());
    }
}

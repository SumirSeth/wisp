//! The pointer poll: slides a hidden dock in when the pointer reaches its
//! screen edge, and out once the pointer has been away for a moment.

use windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices};

use super::*;

/// Whether the pointer has reached the dock's own edge of a monitor.
fn at_edge(edge: logic::Edge, monitor: RECT, cursor: POINT) -> bool {
    match edge {
        logic::Edge::Bottom => cursor.y >= monitor.bottom - 2,
        logic::Edge::Left => cursor.x <= monitor.left + 2,
        logic::Edge::Right => cursor.x >= monitor.right - 2,
    }
}

fn pointer_near_dock(
    edge: logic::Edge,
    rect: RECT,
    dock_monitor: RECT,
    cursor: POINT,
    slack: i32,
    find_cursor_monitor: impl FnOnce(POINT) -> Option<RECT>,
) -> bool {
    logic::near_dock(
        edge,
        rect,
        (dock_monitor != RECT::default()).then_some(dock_monitor),
        cursor,
        slack,
    ) || find_cursor_monitor(cursor).is_some_and(|monitor| {
        // Resting anywhere on this screen's edge keeps the dock revealed.
        monitor == dock_monitor
            && at_edge(edge, monitor, cursor)
            && if edge.vertical() {
                rect.top < monitor.bottom && rect.bottom > monitor.top
            } else {
                rect.left < monitor.right && rect.right > monitor.left
            }
    })
}

impl State {
    /// The near third of a monitor, where a hidden dock listens for movement.
    fn near_edge(&self, monitor: RECT, cursor: POINT) -> bool {
        match self.edge {
            logic::Edge::Bottom => cursor.y >= monitor.bottom - (monitor.bottom - monitor.top) / 3,
            logic::Edge::Left => {
                cursor.x <= monitor.left + (monitor.right - monitor.left) / 3
                    && (monitor.top..monitor.bottom).contains(&cursor.y)
            }
            logic::Edge::Right => {
                cursor.x >= monitor.right - (monitor.right - monitor.left) / 3
                    && (monitor.top..monitor.bottom).contains(&cursor.y)
            }
        }
    }

    fn moves_toward_edge(&self, previous: POINT, cursor: POINT) -> bool {
        match self.edge {
            logic::Edge::Bottom => cursor.y > previous.y,
            logic::Edge::Left => cursor.x < previous.x,
            logic::Edge::Right => cursor.x > previous.x,
        }
    }

    /// The dock's span along the edge it hides behind, used to decide whether
    /// crossing a shared monitor seam belongs to this dock.
    fn edge_span(&self, monitor: RECT, dpi: u32) -> std::ops::Range<i32> {
        let available = if self.edge.vertical() {
            monitor.bottom - monitor.top
        } else {
            monitor.right - monitor.left
        };
        let (_, _, along, _, _, _) = self.dimensions(available, dpi, self.scroll);
        let start = if self.edge.vertical() {
            monitor.top + (available - along) / 2
        } else {
            monitor.left + (available - along) / 2
        };
        start..start + along
    }

    /// Whether the pointer moves toward the dock's edge, across a shared seam.
    fn crossing_toward(&self, previous: POINT, cursor: POINT, upper: RECT, lower: RECT) -> bool {
        match self.edge {
            logic::Edge::Bottom => cursor.y > previous.y && upper.bottom == lower.top,
            logic::Edge::Left => cursor.x < previous.x && upper.left == lower.right,
            logic::Edge::Right => cursor.x > previous.x && upper.right == lower.left,
        }
    }

    /// Slides the dock in when the pointer reaches its screen edge, and out
    /// once it has been away for a moment.
    /// `waiting`: a menu or a launch of the dock's is waiting on the user.
    pub(super) fn poll(&mut self, waiting: bool) {
        let _span = crate::util::perf::Span::new("dock_poll");
        if self.locked {
            self.listen(false);
            self.edge_previous = None;
            self.edge_held = None;
            if self.revealed {
                self.retract();
                self.revealed = false;
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            self.set_poll(QUIET_POLL_MS);
            return;
        }
        let Some(mut cursor) = cursor_pos() else {
            self.edge_previous = None;
            return;
        };
        self.hold_edge_crossing(&mut cursor);
        let hidden = !self.revealed && self.slide.is_none();
        let fullscreen = fullscreen_foreground();
        self.set_fullscreen(fullscreen);
        if !hidden && fullscreen && !self.revealed_over_fullscreen() {
            self.retract();
            self.revealed = false;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            return;
        }
        if self.press.is_some() && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
            self.finish_press(true);
        }
        if !self.revealed {
            self.prune_attention();
            let pending_attention = (self.has_revealable_attention(Some(cursor))
                || self.plugins.has_attention() && !self.attention_blocked_by_fullscreen(Some(cursor)))
                && !self.switching_desktops();
            if ((!self.autohide || self.dodge_windows && !self.overlapped) && !fullscreen) || pending_attention {
                // Back after a fullscreen app, after the launcher closed, or for a waiting prompt.
                if pending_attention && self.autohide && self.fixed.is_none() && self.reveal_at.is_none() {
                    self.reveal_at = Some(cursor);
                }
                self.reveal();
                if pending_attention {
                    self.start_poll(POLL_MS);
                }
                return;
            }
            // Dragging along the bottom edge, such as a scroll bar, is not a request for the dock.
            let dragging = mouse_button_down();
            let moved = cursor != self.last_cursor;
            self.last_cursor = cursor;
            // On a chosen screen, other screens' edges don't count.
            let monitor = cursor_monitor(cursor).filter(|m| self.fixed.is_none_or(|fixed| fixed == *m));
            let at_edge = monitor.is_some_and(|m| at_edge(self.edge, m, cursor));
            self.reveal_at = None;
            let near_edge = monitor.is_some_and(|m| self.near_edge(m, cursor));
            if !dragging && at_edge {
                // Query the shell only for a real edge reveal, on the screen
                // it would reveal on (which may differ from the last dock screen).
                if !self.over_fullscreen && monitor.is_some_and(edge_blocked_by_fullscreen) {
                    self.listen(false);
                    self.set_poll(POLL_MS);
                    return;
                }
                self.fullscreen_reveal = Some(unsafe { GetForegroundWindow() });
                self.listen(false);
                self.reveal_at = Some(cursor);
                self.reveal();
                self.start_poll(POLL_MS);
            } else if !near_edge {
                // Away from the edge, the slow poll is enough.
                self.listen(false);
                self.set_poll(POLL_MS);
            } else if moved {
                // Over a full-screen app, the slow poll is enough. The check
                // runs only when the pointer starts to move, so a resting
                // pointer costs no more than before.
                self.still_polls = 0;
                self.listen(false);
                let fast = self.poll_ms == NEAR_POLL_MS || !fullscreen_foreground();
                self.set_poll(if fast { NEAR_POLL_MS } else { POLL_MS });
            } else if self.still_polls < STILL_POLLS {
                // A resting pointer can't reach the edge. Poll slowly until it
                // moves again, and let Windows report that movement unless a
                // full-screen app is in front. Checked once per rest.
                self.still_polls += 1;
                if self.still_polls == STILL_POLLS {
                    if !fullscreen_foreground() {
                        self.listen(true);
                    }
                    self.set_poll(POLL_MS);
                }
            }
            return;
        }
        self.listen(false);
        // Once the dock hides, a resting pointer counts its rest afresh.
        self.still_polls = 0;
        if (self.autohide || fullscreen) && self.poll_ms != POLL_MS {
            // HIDE_AFTER counts slow polls.
            self.start_poll(POLL_MS);
        }
        let mut rect = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut rect) };
        if poll_flyout_clicks(self.flyout_open, self.held, self.flyout_menu.is_some()) && mouse_button_down() {
            let mut flyout = RECT::default();
            let _ = unsafe { GetWindowRect(self.flyout, &mut flyout) };
            let inside =
                |r: &RECT| cursor.x >= r.left && cursor.x < r.right && cursor.y >= r.top && cursor.y < r.bottom;
            if !inside(&flyout) && !inside(&rect) {
                self.close_flyout();
            }
        }
        let slack = (12 * self.dpi / 96) as i32;
        // The gap between the dock and its edge counts as on it, so the pointer
        // can rest there. The dock stays while its flyout is open.
        let mut windows_rect = RECT::default();
        let windows_open = unsafe { IsWindowVisible(self.windows) }.as_bool()
            && unsafe { GetWindowRect(self.windows, &mut windows_rect) }.is_ok();
        let now = Instant::now();
        if windows_open {
            self.record_windows_aim(cursor, now);
        }
        let over_windows = windows_open
            && (cursor.x >= windows_rect.left
                && cursor.x < windows_rect.right
                && cursor.y >= windows_rect.top
                && cursor.y < windows_rect.bottom
                || self.aiming_at_windows(now));
        // The dock stays under its own menu, wherever the pointer goes in it.
        let near = (!self.autohide
            || self.dodge_windows && !self.overlapped
            || self.has_visible_attention()
            || self.plugins.has_attention())
            && !fullscreen
            || waiting
            || self.held
            || self.press.is_some()
            || self.flyout_open
            || over_windows
            || self.over_card(cursor)
            || self.card.is_some() && self.aiming_at_card(now)
            || pointer_near_dock(self.edge, rect, self.monitor_bounds, cursor, slack, cursor_monitor);
        if near {
            self.away = 0;
        } else {
            self.away += 1;
            if self.away >= HIDE_AFTER {
                self.hide_tip();
                self.hide_windows();
                self.revealed = false;
                self.reveal_at = None;
                self.radio_worker.hide();
                self.start_slide(1.0);
                return;
            }
        }
        if !self.autohide && !fullscreen {
            // Nothing to count: only fullscreen apps and clicks away from the
            // flyout matter, and the flyout and window list need a quick answer.
            let busy = self.press.is_some() || self.flyout_open || windows_open || self.held;
            self.set_poll(if busy { POLL_MS } else { QUIET_POLL_MS });
        }
    }

    /// Checks sampled motion toward the dock's edge, with no hook or clipping.
    fn hold_edge_crossing(&mut self, cursor: &mut POINT) {
        let dragging = mouse_button_down();
        if !self.visible || !self.autohide || self.suspended || self.held || self.locked || dragging {
            self.edge_previous = None;
            self.edge_held = None;
            return;
        }
        let previous = self.edge_previous.replace((*cursor, Instant::now()));
        // Test the latch before resetting it: the second push can land well
        // below the edge in a single poll and must still pass through freely.
        let already_held = self.edge_held.is_some();
        if !self.revealed
            && !already_held
            && let Some((previous, sampled)) = previous
            && self.moves_toward_edge(previous, *cursor)
            && logic::glided(previous, *cursor, sampled.elapsed())
            && let Some(upper) = cursor_monitor(previous)
            && let Some(lower) = cursor_monitor(*cursor)
            && self.crossing_toward(previous, *cursor, upper, lower)
            && self.fixed.is_none_or(|fixed| fixed == upper)
            && if self.edge.vertical() {
                !edge_blocked_by_fullscreen(upper)
            } else {
                !fullscreen_foreground()
            }
        {
            let mut dpi_x = 96;
            let mut dpi_y = 96;
            let monitor = unsafe { MonitorFromPoint(previous, MONITOR_DEFAULTTONULL) };
            if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok() {
                let dpi = if self.edge.vertical() { dpi_y } else { dpi_x }.max(96);
                let span = self.edge_span(upper, dpi);
                if let Some(held) = logic::edge_hold(self.edge, &[upper, lower], previous, *cursor, span.clone(), false)
                    && unsafe { SetCursorPos(held.x, held.y) }.is_ok()
                {
                    *cursor = held;
                    self.edge_previous = Some((held, Instant::now()));
                    self.edge_held = Some((upper, span));
                }
            }
        }
        if self
            .edge_held
            .as_ref()
            .is_some_and(|(upper, span)| !logic::at_held_edge_on(self.edge, *upper, *cursor, span))
        {
            self.edge_held = None;
        }
    }

    /// Starts or restarts the poll timer at `ms`.
    pub(super) fn start_poll(&mut self, ms: u32) {
        self.poll_ms = ms;
        unsafe {
            SetTimer(Some(self.hwnd), POLL_TIMER, ms, None);
        }
    }

    /// Changes the poll timer to `ms` unless it already runs at that interval.
    pub(super) fn set_poll(&mut self, ms: u32) {
        if ms != self.poll_ms {
            self.start_poll(ms);
        }
    }

    /// Asks Windows to report pointer movement (`WM_INPUT`), or stops it. Only
    /// a resting pointer listens; a moving one is followed by the fast poll.
    pub(super) fn listen(&mut self, on: bool) {
        if self.listening == on {
            return;
        }
        let device = RAWINPUTDEVICE {
            // The generic desktop page's mouse.
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
            hwndTarget: if on { self.hwnd } else { HWND::default() },
        };
        let result = unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) };
        if let Err(error) = &result {
            eprintln!("Dock pointer listener: {error}");
        }
        // Without the listener, a resting pointer keeps the slow poll as before.
        self.listening = on && result.is_ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_returning_screens_bottom_edge_does_not_keep_the_dock_up() {
        let dock_monitor = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let returning = RECT {
            top: dock_monitor.bottom,
            bottom: 2160,
            ..dock_monitor
        };
        let dock = RECT {
            left: 600,
            top: 1000,
            right: 1320,
            bottom: 1068,
        };
        // The dock is revealed on its own edge, even beside its icons.
        let on_own_edge = POINT { x: 300, y: 1079 };
        assert!(pointer_near_dock(
            logic::Edge::Bottom,
            dock,
            dock_monitor,
            on_own_edge,
            12,
            |_| Some(dock_monitor),
        ));
        // The screen below comes back and the pointer rests on its bottom edge.
        let on_returning_edge = POINT { x: 300, y: 2159 };
        assert!(!pointer_near_dock(
            logic::Edge::Bottom,
            dock,
            dock_monitor,
            on_returning_edge,
            12,
            |_| Some(returning),
        ));
    }
}

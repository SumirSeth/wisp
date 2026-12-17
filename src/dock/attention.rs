//! Windows that ask for attention, as a flashing taskbar button does: their
//! app's icon pulses, and a hidden dock slides in to show it.

use super::*;

impl State {
    pub(super) fn prune_attention(&mut self) -> bool {
        if self.attention.is_empty() {
            return false;
        }
        let mut changed = false;
        let foreground = unsafe { GetForegroundWindow() }.0 as isize;
        if foreground != 0 {
            changed |= self.attention.clear(foreground);
            changed |= self.attention.clear(open_windows::root_owner(foreground));
        }
        changed |= self.attention.retain_live(
            open_windows::is_live_attention_window,
            open_windows::is_live_popup_window,
        );
        changed
    }

    pub(super) fn has_revealable_attention(&self, cursor: Option<POINT>) -> bool {
        if self.attention.is_empty() || self.attention_blocked_by_fullscreen(cursor) {
            return false;
        }
        let foreground = unsafe { GetForegroundWindow() }.0 as isize;
        self.attention
            .any(|hwnd| !open_windows::is_attention_satisfied(foreground, hwnd) && self.window_has_slot(hwnd))
    }

    pub(super) fn has_visible_attention(&self) -> bool {
        if self.attention.is_empty() {
            return false;
        }
        let foreground = unsafe { GetForegroundWindow() }.0 as isize;
        self.items.iter().any(|item| {
            item.windows.iter().any(|window| {
                !open_windows::is_attention_satisfied(foreground, window.hwnd) && self.attention.contains(window.hwnd)
            })
        })
    }

    fn invalidate_attention(&self) {
        unsafe {
            if self.can_paint_dock() {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            if IsWindowVisible(self.windows).as_bool() {
                let _ = InvalidateRect(Some(self.windows), None, false);
            }
        }
    }

    pub(super) fn clear_attention(&mut self, hwnd: isize) {
        if self.attention.is_empty() {
            return;
        }
        let mut changed = self.attention.clear(hwnd);
        changed |= self.attention.clear(open_windows::root_owner(hwnd));
        if changed {
            self.attention_cleared();
        }
    }

    pub(super) fn attention_cleared(&mut self) {
        self.attention_pulse = self.animations_enabled
            && self.can_paint_dock()
            && self.attention.animating(Instant::now(), crate::util::perf::slowdown());
        self.invalidate_attention();
    }

    pub(super) fn step_attention(&mut self) {
        if !self.animations_enabled || !self.can_paint_dock() {
            self.attention_pulse = false;
            return;
        }
        self.attention_pulse = self.attention.animating(Instant::now(), crate::util::perf::slowdown());
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub(super) fn reveal_for_attention(&mut self, target: isize) {
        if !self.visible || self.suspended || self.locked {
            self.attention_pulse = false;
            return;
        }
        let cursor =
            (!self.revealed && self.autohide && self.fixed.is_none()).then(|| cursor_pos().unwrap_or_default());
        if self.attention_blocked_by_fullscreen(cursor) {
            self.attention_pulse = false;
            return;
        }
        self.attention_pulse = self.animations_enabled;
        if !self.revealed {
            self.listen(false);
            self.reveal_at = cursor;
            self.reveal();
            self.start_poll(POLL_MS);
            if self.attention_pulse {
                self.request_frame();
            }
            return;
        }
        let known = self
            .items
            .iter()
            .any(|item| item.windows.iter().any(|window| window.hwnd == target));
        if !known {
            self.refresh();
        } else if self.attention_scroll_ready() {
            if self.button_count() > self.capacity {
                self.place();
            } else {
                self.scroll_to_attention = false;
            }
        }
        if self.attention_pulse {
            self.request_frame();
        }
        self.invalidate_attention();
    }

    pub(super) fn attention_scroll_ready(&self) -> bool {
        self.scroll_to_attention
            && self.press.is_none()
            && [VK_LBUTTON, VK_MBUTTON, VK_RBUTTON]
                .into_iter()
                .all(|button| unsafe { GetKeyState(button.0 as i32) } >= 0)
    }

    pub(super) fn finish_attention_scroll(&mut self) {
        if self.revealed && self.attention_scroll_ready() {
            self.place();
            self.invalidate_attention();
        }
    }
}

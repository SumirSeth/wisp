use super::*;
use std::time::{Duration, Instant};

pub(super) const TIMER: usize = 45;
const DWELL_MS: u32 = 500;

#[derive(Default)]
pub(super) enum Tooltip {
    #[default]
    Hidden,
    Waiting {
        index: usize,
        point: LPARAM,
        deadline: Instant,
    },
    Visible(usize),
}

impl Settings {
    pub(super) fn dismiss_tooltip(&mut self) -> bool {
        match std::mem::take(&mut self.tooltip) {
            Tooltip::Waiting { .. } => {
                self.stop_tooltip_timer();
                false
            }
            Tooltip::Visible(_) => true,
            Tooltip::Hidden => false,
        }
    }

    fn stop_tooltip_timer(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER);
            }
        }
    }

    fn tooltip_target(&self, index: usize) -> Option<(&'static str, D2D_RECT_F)> {
        let (text, mut anchor) = self.controls.get(index)?.tooltip()?;
        if index >= SIDEBAR_COUNT {
            anchor.top = (anchor.top - self.scroll).max(self.content_top());
            anchor.bottom -= self.scroll;
        }
        anchor.bottom = anchor.bottom.min(self.height);
        (anchor.bottom > anchor.top).then_some((text, anchor))
    }

    pub(super) fn visible_tooltip(&self) -> Option<(&'static str, D2D_RECT_F)> {
        match self.tooltip {
            Tooltip::Visible(index) => self.tooltip_target(index),
            _ => None,
        }
    }

    pub(super) fn focus_tooltip(&mut self) {
        if let Some(index) = self.focus.filter(|&index| self.tooltip_target(index).is_some()) {
            self.tooltip = Tooltip::Visible(index);
        }
    }

    pub(super) fn hover_tooltip(&mut self, point: LPARAM, now: Instant) -> bool {
        let (x, y) = self.pointer(point);
        let target = (0..self.controls.len()).rev().find(|&index| {
            self.tooltip_target(index)
                .is_some_and(|(_, anchor)| controls::contains(anchor, x, y))
        });
        match self.tooltip {
            Tooltip::Visible(index) if target == Some(index) => return false,
            Tooltip::Waiting { index, point: last, .. } if target == Some(index) && last == point => return false,
            _ => {}
        }
        let redraw = self.dismiss_tooltip();
        if let Some(index) = target {
            // Reset the dwell on movement. A stale WM_TIMER from the previous
            // arm is ignored until this deadline.
            let armed = self.hwnd.is_invalid() || unsafe { SetTimer(Some(self.hwnd), TIMER, DWELL_MS, None) != 0 };
            if armed {
                self.tooltip = Tooltip::Waiting {
                    index,
                    point,
                    deadline: now + Duration::from_millis(DWELL_MS.into()),
                };
            }
        }
        redraw
    }

    pub(super) fn show_hover_tooltip(&mut self, now: Instant) -> bool {
        if let Tooltip::Waiting { index, deadline, .. } = self.tooltip
            && now >= deadline
        {
            self.stop_tooltip_timer();
            self.tooltip = Tooltip::Visible(index);
            return true;
        }
        false
    }
}

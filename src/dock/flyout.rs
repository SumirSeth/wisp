//! The tray flyout: the popup behind the chevron, with the notification
//! icons the dock's row doesn't show.

use super::*;

impl State {
    pub(super) fn flyout_icons(&self) -> &[usize] {
        &self.hidden[..self.hidden.len().min(self.flyout_limit)]
    }

    pub(super) fn flyout_geometry(&self) -> motion::FlyoutGeometry {
        motion::FlyoutGeometry::new(
            self.flyout_size(),
            self.flyout_columns,
            self.flyout_settle,
            self.motion_sample,
        )
    }

    pub(super) fn flyout_cell(&self, geometry: &motion::FlyoutGeometry, index: usize) -> ([f32; 4], f32) {
        let key = self.tray[self.hidden[index]].icon.key();
        geometry.cell(index, self.tray_motion.get(&key), self.motion_sample)
    }

    /// A flyout cell's animated rectangle on screen, in physical pixels.
    pub(super) fn cell_rect(&self, index: usize) -> RECT {
        let scale = self.scale();
        let mut flyout = RECT::default();
        let _ = unsafe { GetWindowRect(self.flyout, &mut flyout) };
        let ([left, top, right, bottom], _) = self.flyout_cell(&self.flyout_geometry(), index);
        let px = |dip: f32| (dip * scale).round() as i32;
        RECT {
            left: flyout.left + px(left),
            top: flyout.top + px(top),
            right: flyout.left + px(right),
            bottom: flyout.top + px(bottom),
        }
    }

    pub(super) fn flyout_hit(&self, lp: LPARAM) -> Option<usize> {
        let (x, y) = self.client_dips(lp);
        let geometry = self.flyout_geometry();
        if geometry.zoom == 1.0 && self.tray_motion.is_empty() {
            return logic::flyout_hit_with_columns(x, y, self.flyout_icons().len(), self.flyout_columns);
        }
        (0..self.flyout_icons().len()).rev().find(|&index| {
            let (rect, opacity) = self.flyout_cell(&geometry, index);
            opacity > 0.0 && motion::contains(rect, x, y)
        })
    }

    pub(super) fn toggle_flyout(&mut self) {
        if self.flyout_open {
            self.close_flyout();
        } else {
            self.open_flyout();
        }
    }

    pub(super) fn open_flyout(&mut self) {
        if self.tray_host.is_none() || self.hidden.is_empty() {
            return;
        }
        self.hide_tip();
        self.hide_windows();
        self.flyout_open = true;
        self.flyout_hover = None;
        self.flyout_settle = self.animations_enabled.then(Instant::now);
        if self.flyout_settle.is_some() {
            self.request_motion_tick();
        }
        self.layout_flyout();
        if !self.flyout_open {
            return;
        }
        unsafe {
            let _ = SetWindowPos(
                self.flyout,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.flyout, SW_SHOWNA);
            // The click on the chevron lets Wisp take the foreground, which
            // the flyout needs for Esc and to close on a click elsewhere.
            if !self.held {
                let _ = SetForegroundWindow(self.flyout);
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        self.publish_rects();
    }

    pub(super) fn flyout_size(&self) -> (f32, f32) {
        let mut size = logic::flyout_size_with_columns(self.flyout_icons().len(), self.flyout_columns);
        for (x, y) in self
            .tray_motion
            .values()
            .chain(self.tray_exits.iter().map(|exit| &exit.motion))
            .filter_map(|transition| transition.cell)
        {
            let edge = logic::FLYOUT_CELL + logic::FLYOUT_PAD;
            size.0 = size.0.max(x.from.max(x.to) + edge);
            size.1 = size.1.max(y.from.max(y.to) + edge);
        }
        if self.flyout_limit != usize::MAX {
            let (width, height) = logic::flyout_size_with_columns(self.flyout_limit, self.flyout_columns);
            size.0 = size.0.min(width);
            size.1 = size.1.min(height);
        }
        size
    }

    /// Sizes the flyout to its icons and places it just off the dock.
    pub(super) fn layout_flyout(&mut self) {
        let info = self.window_monitor_info().unwrap_or_default();
        let scale = self.scale();
        let bounds = if self.edge.vertical() {
            info.rcWork
        } else {
            info.rcMonitor
        };
        let margin = (logic::FLYOUT_GAP * scale).round() as i32;
        if self.edge.vertical() {
            let wide = self.side_popup_width(bounds, margin) as f32 / scale;
            let tall = (bounds.bottom - bounds.top - 2 * margin) as f32 / scale;
            let (columns, limit) = logic::side_flyout_grid(self.hidden.len(), wide, tall);
            if limit == 0 {
                self.close_flyout();
                return;
            }
            if (self.flyout_columns, self.flyout_limit) != (columns, limit) {
                let old = tray_positions(&self.tray, &self.inline, self.flyout_icons(), self.flyout_columns);
                self.flyout_columns = columns;
                self.flyout_limit = limit;
                let next = tray_positions(&self.tray, &self.inline, self.flyout_icons(), columns);
                self.update_tray_motion(&[], old, &next);
                if self.flyout_hover.is_some_and(|i| i >= self.flyout_icons().len()) {
                    self.flyout_hover = None;
                }
                if matches!(self.tip_target, Some(tray::Tip::Flyout(i)) if i >= self.flyout_icons().len()) {
                    self.hide_tip();
                }
            }
        }
        let (width, height) = self.flyout_size();
        if width == 0.0 {
            self.close_flyout();
            return;
        }
        let (width, height) = ((width * scale).round() as i32, (height * scale).round() as i32);
        let Some(chevron) = self.part_rect(logic::Part::Chevron) else {
            return;
        };
        let (x, y) = self.popup_origin(chevron, width, height, margin, bounds);
        unsafe {
            // Tray updates can relayout an open flyout while an app's menu
            // sits above it. Preserve that order until the flyout opens again.
            let _ = SetWindowPos(self.flyout, None, x, y, width, height, SWP_NOACTIVATE | SWP_NOZORDER);
            let _ = InvalidateRect(Some(self.flyout), None, false);
        }
    }

    pub(super) fn close_flyout(&mut self) {
        if !self.flyout_open {
            return;
        }
        self.flyout_open = false;
        self.flyout_hover = None;
        self.end_flyout_menu();
        self.flyout_settle = None;
        if matches!(self.tip_target, Some(tray::Tip::Flyout(_))) {
            self.hide_tip();
        }
        unsafe {
            let _ = ShowWindow(self.flyout, SW_HIDE);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        self.publish_rects();
    }

    /// Keeps the flyout's opening bounce running until it settles.
    pub(super) fn step_flyout_settle(&mut self) -> bool {
        if self
            .flyout_settle
            .is_some_and(|started| started.elapsed() >= Duration::from_millis(motion::FLYOUT_SETTLE_MS))
        {
            self.flyout_settle = None;
        }
        self.flyout_settle.is_some()
    }
}

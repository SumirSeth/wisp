//! The tray flyout: the popup behind the chevron, with the notification
//! icons the dock's row doesn't show.

use super::*;

impl State {
    pub(super) fn flyout_icons(&self) -> &[usize] {
        &self.hidden[..self.hidden.len().min(self.flyout_limit)]
    }

    pub(super) fn flyout_layout(&self) -> motion::FlyoutLayout {
        match self.flyout_presenter {
            TrayFlyoutPresenter::Grid => motion::FlyoutLayout::Grid {
                columns: self.flyout_columns,
            },
            TrayFlyoutPresenter::List { .. } => motion::FlyoutLayout::List {
                scroll: self.flyout_scroll,
            },
        }
    }

    pub(super) fn flyout_geometry(&self) -> motion::FlyoutGeometry {
        motion::FlyoutGeometry::new(self.flyout_size(), self.flyout_layout())
    }

    fn flyout_cell(&self, geometry: &motion::FlyoutGeometry, index: usize) -> motion::FlyoutCell {
        let key = self.tray[self.hidden[index]].icon.key();
        geometry.cell(index, self.tray_motion.get(&key), self.motion_sample)
    }

    /// The visible part of the animated icon cell, in physical screen pixels.
    pub(super) fn cell_rect(&self, geometry: &motion::FlyoutGeometry, window: RECT, index: usize) -> Option<RECT> {
        self.flyout_icons().get(index)?;
        let [left, top, right, bottom] = geometry.published_icon(&self.flyout_cell(geometry, index))?;
        let scale = self.scale();
        let px = |dip: f32| (dip * scale).round() as i32;
        let rect = RECT {
            left: window.left + px(left),
            top: window.top + px(top),
            right: window.left + px(right),
            bottom: window.top + px(bottom),
        };
        (!geometry.is_list() || (rect.left < rect.right && rect.top < rect.bottom)).then_some(rect)
    }

    pub(super) fn flyout_window_rect(&self) -> RECT {
        let mut window = RECT::default();
        let _ = unsafe { GetWindowRect(self.flyout, &mut window) };
        window
    }

    pub(super) fn flyout_hit(&self, lp: LPARAM) -> Option<usize> {
        let (x, y) = self.client_dips(lp);
        let geometry = self.flyout_geometry();
        let count = self.flyout_icons().len();
        if !geometry.is_list() && self.tray_motion.is_empty() {
            let index = logic::flyout_hit_with_columns(x, y, count, self.flyout_columns)?;
            return geometry
                .hits(&self.flyout_cell(&geometry, index), x, y)
                .then_some(index);
        }
        (0..count)
            .rev()
            .find(|&index| geometry.hits(&self.flyout_cell(&geometry, index), x, y))
    }

    pub(super) fn refresh_flyout_labels(&mut self) {
        if self.flyout_open && self.flyout_presenter.is_list() {
            self.flyout_labels = self
                .tray
                .iter()
                .map(|shown| {
                    let app = shown
                        .icon
                        .exes
                        .iter()
                        .find_map(|exe| logic::match_app(&self.apps, exe, None));
                    let shared_owner = shown.icon.exes.iter().any(|exe| {
                        let name = open_windows::program_name(exe);
                        flyout_presenter::shared_app(name)
                    });
                    let label =
                        flyout_presenter::label(app.map(|app| app.name.as_str()), &shown.icon.tip, shared_owner);
                    let width = self.flyout_renderer.measure_tray_label(&label).unwrap_or(0.0);
                    (label, width)
                })
                .collect();
        }
    }

    fn max_flyout_scroll(&self) -> f32 {
        (self.hidden.len() as f32 * motion::LIST_ROW - self.flyout_list_size.1).max(0.0)
    }

    pub(super) fn scroll_flyout(&mut self, delta: i16, lp: LPARAM) {
        let scroll = (self.flyout_scroll - f32::from(delta) * (3.0 * motion::LIST_ROW / WHEEL_DELTA as f32))
            .clamp(0.0, self.max_flyout_scroll());
        if self.flyout_scroll == scroll {
            return;
        }
        self.flyout_scroll = scroll;
        let mut point = POINT {
            x: (lp.0 as i16).into(),
            y: ((lp.0 >> 16) as i16).into(),
        };
        unsafe {
            let _ = ScreenToClient(self.flyout, &mut point);
        }
        self.hide_tip();
        self.flyout_hover = self.flyout_hit(point_lparam(point));
        self.hover_tip(self.flyout_hover.map(tray::Tip::Flyout));
        self.publish_rects();
        unsafe {
            let _ = InvalidateRect(Some(self.flyout), None, false);
        }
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
        self.flyout_scroll = 0.0;
        self.refresh_flyout_labels();
        self.flyout_hover = None;
        self.layout_flyout();
        if !self.flyout_open {
            return;
        }
        if self.flyout_reveal.active() {
            self.request_frame();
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
        if self.flyout_presenter.is_list() {
            return self.flyout_list_size;
        }
        let mut size = logic::flyout_size_with_columns(self.flyout_icons().len(), self.flyout_columns);
        for (x, y) in self
            .tray_motion
            .values()
            .chain(self.tray_exits.iter().map(|exit| &exit.motion))
            .filter_map(|transition| transition.cell)
        {
            let edge = logic::FLYOUT_CELL + logic::FLYOUT_PAD;
            let (x, y) = (x.span(), y.span());
            size.0 = size.0.max(x.0.max(x.1) + edge);
            size.1 = size.1.max(y.0.max(y.1) + edge);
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
        let bounds = if self.flyout_presenter.is_list() || self.edge.vertical() {
            info.rcWork
        } else {
            info.rcMonitor
        };
        let margin = (logic::FLYOUT_GAP * scale).round() as i32;
        if let TrayFlyoutPresenter::List { max_width } = self.flyout_presenter {
            let available = self.side_popup_width(bounds, margin) as f32 / scale;
            let work_height = (bounds.bottom - bounds.top) as f32 / scale;
            let label_width = self
                .hidden
                .iter()
                .filter_map(|&index| self.flyout_labels.get(index))
                .map(|(_, width)| *width)
                .fold(0.0, f32::max);
            self.flyout_list_size =
                motion::list_size(self.hidden.len(), label_width, available, work_height, max_width);
            let scroll = self.flyout_scroll.min(self.max_flyout_scroll());
            if scroll != self.flyout_scroll {
                self.flyout_scroll = scroll;
                self.flyout_hover = None;
                self.hide_tip();
            }
        } else if self.edge.vertical() {
            let wide = self.side_popup_width(bounds, margin) as f32 / scale;
            let tall = (bounds.bottom - bounds.top - 2 * margin) as f32 / scale;
            let (columns, limit) = logic::side_flyout_grid(self.hidden.len(), wide, tall);
            if limit == 0 {
                self.close_flyout();
                return;
            }
            if (self.flyout_columns, self.flyout_limit) != (columns, limit) {
                let old = tray_positions(&self.tray, &self.inline, self.flyout_icons(), self.flyout_layout());
                self.flyout_columns = columns;
                self.flyout_limit = limit;
                let next = tray_positions(&self.tray, &self.inline, self.flyout_icons(), self.flyout_layout());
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
        let now = Instant::now();
        self.flyout_reveal.show(now, (x, y, self.edge));
        if !self.animations_enabled {
            self.flyout_reveal.snap();
        }
        unsafe {
            // Tray updates can relayout an open flyout while an app's menu
            // sits above it. Preserve that order until the flyout opens again.
            let _ = SetWindowPos(self.flyout, None, x, y, width, height, SWP_NOACTIVATE | SWP_NOZORDER);
        }
        self.flyout_reveal.apply(self.flyout, self.dpi, now);
        unsafe {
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
        if matches!(self.tip_target, Some(tray::Tip::Flyout(_))) {
            self.hide_tip();
        }
        let now = Instant::now();
        self.flyout_reveal.hide(now);
        if !self.animations_enabled {
            self.flyout_reveal.snap();
        }
        if self.flyout_reveal.active() {
            self.request_frame();
        } else {
            self.finish_close_flyout();
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Hides the flyout once its reveal has faded out.
    pub(super) fn finish_close_flyout(&mut self) {
        self.flyout_labels.clear();
        unsafe {
            let _ = ShowWindow(self.flyout, SW_HIDE);
        }
        self.flyout_reveal.reset(self.flyout);
        self.publish_rects();
    }
}

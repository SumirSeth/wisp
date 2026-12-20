//! The window list: the hovered app's windows above its icon, as titles or
//! live previews.

use super::*;

impl State {
    /// Lists the windows of the app under the pointer, or of none.
    pub(super) fn hover_windows(&mut self, slot: Option<usize>) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), WINDOWS_HIDE_TIMER);
        }
        let slot = slot.filter(|&slot| {
            self.button_at(slot)
                .is_some_and(|button| self.show_button_windows(button))
        });
        let now = Instant::now();
        let over = slot.is_some() || self.hover.is_some() || self.hover_part.is_some();
        let entry = self.hover_entry(now, over);
        if self.windows_slot == slot && self.windows_pending.is_none_or(|pending| Some(pending) == slot) {
            // Returning to the same icon during a fade out should keep it open.
            if slot.is_some() {
                self.cancel_thumb_hide();
            }
            return;
        }
        let Some(slot) = slot else {
            self.windows_pending = None;
            if entry.wait || over {
                self.hide_windows();
            } else if self.windows_showing(now) {
                // Keep it through the grace period, so a gap or a divider
                // between items does not cool the hover.
                if let Some(ms) = self.hover_warmth.remaining_ms(now) {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), WINDOWS_HIDE_TIMER, ms, None);
                    }
                }
            }
            return;
        };
        if entry.wait {
            let shown = self.windows_slot.is_some();
            self.hide_windows();
            self.windows_slot = Some(slot);
            self.hide_tip();
            unsafe {
                let _ = SetTimer(Some(self.hwnd), WINDOWS_TIMER, if shown { 0 } else { TIP_MS }, None);
            }
            return;
        }
        // Warm: let the pointer rest a moment, so sweeping across the dock
        // does not flash a list for every icon. The shown list stays put.
        if entry.dwell && self.windows_pending != Some(slot) {
            self.windows_pending = Some(slot);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), WINDOWS_TIMER, warmth::WARM_MS, None);
            }
        }
    }

    /// Fires the window list timer: finishes a warm pause or a cold wait.
    pub(super) fn windows_timer(&mut self) {
        self.prefetch_jump_list();
        if let Some(slot) = self.windows_pending.take() {
            // Any pointer move would have re-armed or cleared the pause, so
            // the pointer still rests on the icon.
            self.windows_slot = Some(slot);
            self.show_windows(true);
        } else {
            self.show_windows(false);
        }
    }

    pub(super) fn sync_name_hook(&mut self) {
        if self.presenter.is_none() && self.windows_slot.is_none() {
            self.remove_name_hook();
            return;
        }
        if self.name_hook.is_invalid() {
            self.name_hook = unsafe {
                SetWinEventHook(
                    EVENT_OBJECT_NAMECHANGE,
                    EVENT_OBJECT_NAMECHANGE,
                    None,
                    Some(window_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
        }
    }

    fn remove_name_hook(&mut self) {
        if !self.name_hook.is_invalid() {
            unsafe {
                let _ = UnhookWinEvent(self.name_hook);
            }
            self.name_hook = HWINEVENTHOOK::default();
        }
    }

    /// Drops every live preview when the popup closes or its windows change.
    fn clear_thumbnails(&mut self) {
        self.thumbnails.close();
        unsafe {
            let style = GetWindowLongPtrW(self.windows, GWL_EXSTYLE);
            if style & WS_EX_LAYERED.0 as isize != 0 {
                let _ = SetLayeredWindowAttributes(self.windows, COLORREF(0), 255, LWA_ALPHA);
                SetWindowLongPtrW(self.windows, GWL_EXSTYLE, style & !(WS_EX_LAYERED.0 as isize));
            }
        }
    }

    /// Positions the previews; the popup reveal owns the fade.
    fn place_thumbnails(&mut self) {
        self.thumbnails.place(self.dpi);
    }

    /// Starts the fade in when the popup first appears.
    fn show_thumb_anim(&mut self) {
        let now = Instant::now();
        let Some(rest) = self.windows_reveal.rest() else {
            return;
        };
        self.windows_reveal.show(now, rest);
        if !self.animations_enabled {
            self.windows_reveal.snap();
        }
        self.windows_reveal.apply(self.windows, self.dpi, now);
        if self.windows_reveal.active() {
            self.request_frame();
        }
    }

    /// Starts the fade out, closing at once when there is nothing to animate.
    pub(super) fn hide_thumb_anim(&mut self) {
        if !self.animations_enabled {
            self.hide_windows();
            return;
        }
        let now = Instant::now();
        self.windows_reveal.hide(now);
        if !self.windows_reveal.active() {
            self.hide_windows();
        } else {
            self.request_frame();
        }
    }

    /// Reverses a fade out if the pointer came back before it finished.
    pub(super) fn cancel_thumb_hide(&mut self) {
        let now = Instant::now();
        if self.windows_reveal.hiding()
            && let Some(rest) = self.windows_reveal.rest()
        {
            self.windows_reveal.show(now, rest);
            self.request_frame();
        }
    }

    /// Hides the window list and forgets its windows.
    pub(super) fn hide_windows(&mut self) {
        // Hide before restoring full alpha, so a completed fade cannot flash.
        unsafe {
            let _ = ShowWindow(self.windows, SW_HIDE);
        }
        self.clear_thumbnails();
        if self.presenter.is_none() {
            self.remove_name_hook();
        }
        self.windows_slot = None;
        self.windows_pending = None;
        self.windows_hover = None;
        self.windows_close_hover = None;
        self.windows_rows.clear();
        self.windows_targets.clear();
        self.windows_aim.clear();
        self.windows_reveal.reset(self.windows);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), WINDOWS_TIMER);
            let _ = KillTimer(Some(self.hwnd), WINDOWS_HIDE_TIMER);
        }
    }

    /// Keeps the list a moment while the pointer crosses to it, then hides it.
    pub(super) fn leave_windows(&mut self) {
        if self.windows_pending.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), WINDOWS_TIMER);
            }
        }
        if self.windows_slot.is_none() {
            return;
        }
        let shown = unsafe { IsWindowVisible(self.windows) }.as_bool();
        if !shown {
            // It never appeared, so a pending hover is now stale.
            self.hide_windows();
            return;
        }
        unsafe {
            let _ = SetTimer(Some(self.hwnd), WINDOWS_HIDE_TIMER, WINDOWS_HIDE_MS, None);
        }
    }

    /// Draws the hovered app's windows above its icon, swapping a shown list
    /// at full opacity when `swap`.
    pub(super) fn show_windows(&mut self, swap: bool) {
        unsafe {
            // A warm pause still owns the timer until it fires.
            if self.windows_pending.is_none() {
                let _ = KillTimer(Some(self.hwnd), WINDOWS_TIMER);
            }
        }
        if !self.visible || self.suspended || self.fullscreen || !self.revealed || self.slide_to > 0.5 {
            self.hide_windows();
            return;
        }
        let Some(slot) = self.windows_slot else { return };
        let Some(button) = self.button_at(slot).filter(|&button| self.show_button_windows(button)) else {
            self.hide_windows();
            return;
        };
        let rows = button.window_rows();
        let targets: Vec<isize> = button.windows().iter().map(|window| window.hwnd).collect();
        if rows.is_empty() {
            self.hide_windows();
            return;
        }
        self.windows_hover = None;
        self.windows_close_hover = None;
        self.sync_name_hook();
        self.layout_windows(slot, rows, targets, swap);
        self.windows_aim.clear();
        if let Some(cursor) = cursor_pos() {
            self.record_windows_aim(cursor, Instant::now());
        }
        if !self.autohide && !self.fullscreen {
            self.set_poll(POLL_MS);
        }
        self.show_thumb_anim();
    }

    pub(super) fn record_windows_aim(&mut self, point: POINT, now: Instant) {
        self.windows_aim.record(point, now, self.scale());
    }

    /// Whether the pointer is actively heading toward the open window popup, so
    /// crossing neighboring dock items on a diagonal does not replace or close it.
    pub(super) fn aiming_at_windows(&self, now: Instant) -> bool {
        let Some(slot) = self.windows_slot else {
            return false;
        };
        if self.windows_reveal.hiding() || !unsafe { IsWindowVisible(self.windows) }.as_bool() {
            return false;
        }
        let mut popup = RECT::default();
        if unsafe { GetWindowRect(self.windows, &mut popup) }.is_err() {
            return false;
        }
        self.windows_aim
            .aiming_at_edge(now, self.item_rect(slot), popup, self.scale(), self.edge)
    }

    /// Updates titles by handle, preserving the displayed order and click targets
    /// even when a foreground change has reordered the app's windows.
    pub(super) fn refresh_window_titles(&mut self) {
        let Some(slot) = self.windows_slot.filter(|_| !self.windows_rows.is_empty()) else {
            return;
        };
        let Some(button) = self.button_at(slot) else { return };
        if self.window_list_mode != WindowListMode::Thumbnails {
            let mut rows = self.windows_rows.clone();
            for (row, target) in rows.iter_mut().zip(&self.windows_targets) {
                let Some(window) = button.windows().iter().find(|window| window.hwnd == *target) else {
                    self.hide_windows();
                    return;
                };
                *row = button.item.window_row(window);
            }
            if rows != self.windows_rows {
                self.layout_windows(slot, rows, self.windows_targets.clone(), false);
            }
            return;
        }
        let targets: Vec<_> = button.windows().iter().map(|window| window.hwnd).collect();
        let rows = button.window_rows();
        // Re-layout cached registrations as sources resize or become minimized.
        self.layout_windows(slot, rows, targets, false);
    }

    /// Measures and places the list after its row text changes. A `swap`
    /// replaces a shown list at full opacity instead of revealing it.
    fn layout_windows(&mut self, slot: usize, mut rows: Vec<String>, mut targets: Vec<isize>, swap: bool) {
        let scale = self.scale();
        let thumbnails = self.window_list_mode == WindowListMode::Thumbnails;
        let Some(info) = self.window_monitor_info() else {
            self.hide_windows();
            return;
        };
        let anchor = self.item_rect(slot);
        let gap = (6.0 * scale).round() as i32;
        // Across the bottom the list rises from the dock; down a side it sits
        // beside it and uses the screen's full working height.
        let available = if self.edge.vertical() {
            info.rcWork.bottom - info.rcWork.top - 2 * gap
        } else {
            anchor.top - gap - (info.rcWork.top + gap)
        };
        // Previews wrap into rows and titles into columns, within this width
        // and `available`: the screen's width above a bottom dock, the room
        // beside a side dock.
        let wide = self.side_popup_width(info.rcWork, gap);
        if self.edge.vertical()
            && !thumbnails
            && wide <= (2.0 * (logic::LIST_PAD.0 + logic::LIST_TEXT_PAD) * scale).ceil() as i32
        {
            self.hide_windows();
            return;
        }
        if thumbnails {
            self.thumbnails.sync(self.windows, &targets, self.dpi);
        } else {
            self.clear_thumbnails();
        }
        // Keep the first (most recently used) windows. The last place only
        // reports the rest and has no target or hover highlight.
        let total = self
            .button_at(slot)
            .map_or(targets.len(), |button| button.windows().len());
        let (width, height) = if thumbnails {
            let Some((tiles, grid)) = logic::thumbnail_fit(&self.thumbnails.widths, wide, available, scale) else {
                self.hide_windows();
                return;
            };
            if tiles < rows.len() {
                rows.truncate(tiles);
                targets.truncate(tiles);
                rows.push(format!("+{} more", total - tiles));
            }
            let size = logic::thumbnail_size(&grid, scale);
            self.thumbnails.grid = grid;
            size
        } else {
            let Ok((one_column, _)) = self.windows_renderer.measure_windows(&rows) else {
                self.hide_windows();
                return;
            };
            let pad = 2.0 * logic::LIST_PAD.0;
            let column = ((one_column - pad) * scale).ceil() as i32;
            let max_rows = logic::window_list_rows(available, scale, logic::LIST_PAD.1);
            let list = logic::list_grid(rows.len(), max_rows, column, wide - (pad * scale).ceil() as i32);
            if list.cells() == 0 {
                self.hide_windows();
                return;
            }
            if rows.len() > list.cells() {
                let visible = list.cells() - 1;
                rows.truncate(visible);
                targets.truncate(visible);
                rows.push(format!("+{} more", total - visible));
            }
            self.windows_list = list;
            let width = (((one_column - pad) * list.columns as f32 + pad) * scale).ceil() as i32;
            let height = ((list.rows as f32 * logic::LIST_ROW + 2.0 * logic::LIST_PAD.1) * scale).ceil() as i32;
            (if self.edge.vertical() { width.min(wide) } else { width }, height)
        };
        if width <= 0 {
            self.hide_windows();
            return;
        }
        let (x, y) = self.popup_origin(anchor, width, height, gap, info.rcWork);
        self.hide_tip();
        self.windows_hover = self.windows_hover.filter(|&row| row < targets.len());
        self.windows_close_hover = None;
        self.windows_rows = rows;
        self.windows_targets = targets;
        let rest_top = if self.edge.vertical() {
            y
        } else {
            anchor.top - gap - height
        };
        let now = Instant::now();
        if swap {
            let animate = self.animations_enabled;
            self.windows_reveal.swap(
                self.windows,
                (x, rest_top, self.edge),
                (width, height),
                self.dpi,
                now,
                animate,
            );
        } else {
            let animate = self.animations_enabled;
            self.windows_reveal.present(
                self.windows,
                (x, rest_top, self.edge),
                (width, height),
                self.dpi,
                now,
                animate,
            );
        }
        if thumbnails {
            // A resize can move tiles beneath a stationary pointer.
            if self.windows_hover.is_some()
                && let Some(mut point) = cursor_pos()
                && unsafe { ScreenToClient(self.windows, &mut point) }.as_bool()
            {
                let lp = point_lparam(point);
                self.windows_hover = self.windows_hit(lp);
                self.windows_close_hover = self.windows_close_hit(lp);
            }
            self.thumbnails.visible = self.windows_targets.len();
        }
        self.place_thumbnails();
    }

    /// The window row or preview tile under a popup pointer position.
    pub(super) fn windows_hit(&self, lp: LPARAM) -> Option<usize> {
        let scale = self.scale();
        let (x, y) = self.client_dips(lp);
        if self.window_list_mode == WindowListMode::Thumbnails {
            return logic::thumbnail_hit(x, y, &self.thumbnails.grid, self.windows_targets.len(), scale);
        }
        // Columns share the popup's width, as the list draws them.
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.windows, &mut client) };
        let columns = self.windows_list.columns.max(1) as f32;
        let column = (client.right as f32 / scale - 2.0 * logic::LIST_PAD.0) / columns;
        let col = (x - logic::LIST_PAD.0) / column;
        let row = (y - logic::LIST_PAD.1) / logic::LIST_ROW;
        if col < 0.0 || row < 0.0 || column <= 0.0 {
            return None;
        }
        self.windows_list
            .index(col as usize, row as usize)
            .filter(|&index| index < self.windows_targets.len())
    }

    pub(super) fn windows_popup_closable(&self) -> bool {
        self.windows_slot
            .and_then(|slot| self.item_at(slot))
            .is_none_or(|item| !item.is_uac)
    }

    /// The close button beneath the pointer, excluding text, overflow, and UAC rows.
    pub(super) fn windows_close_hit(&self, lp: LPARAM) -> Option<usize> {
        if self.window_list_mode != WindowListMode::Thumbnails || !self.windows_popup_closable() {
            return None;
        }
        let scale = self.scale();
        let (x, y) = self.client_dips(lp);
        self.windows_hit(lp).filter(|&row| {
            logic::thumbnail_close_hit(x, y, &self.thumbnails.grid, self.windows_targets.len(), row, scale)
        })
    }
}

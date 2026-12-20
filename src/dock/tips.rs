//! Tooltips: the name or details of what the pointer rests on, shown after a
//! short hover.

use super::*;

impl State {
    /// Whether a plugin section's part shows its hover card: the card of a
    /// section that has one, or any button of a section without one.
    fn plugin_card(&self, id: crate::plugins::SectionKey, index: u8) -> bool {
        self.plugins
            .view(id)
            .is_some_and(|view| view.body.hover.is_some() && (view.body.card.is_none() || index == 0))
    }

    /// The part the current card belongs to, if the tip has one.
    pub(super) fn card_part(&self) -> Option<logic::Part> {
        match self.tip_target {
            Some(tray::Tip::Clock) => Some(logic::Part::Clock),
            Some(tray::Tip::Plugin(id, index)) if self.plugin_card(id, index) => Some(logic::Part::Plugin(id, index)),
            _ => None,
        }
    }

    /// The clock's card or a plugin section's hover card, above its part.
    fn show_card(&mut self, swap: bool) -> bool {
        let Some(part) = self.card_part() else {
            return false;
        };
        let Some(anchor) = self.part_rect(part) else {
            return false;
        };
        let now = Instant::now();
        let card = match self.tip_target {
            Some(tray::Tip::Clock) => Card::Clock(calendar::card(&self.clock_zones)),
            Some(tray::Tip::Plugin(id, _)) => {
                let Some(view) = self.plugins.view(id) else {
                    return false;
                };
                let Some(hover) = view.body.hover.as_ref() else {
                    return false;
                };
                let shown = match &self.card {
                    Some(Card::Hover(old)) => old.continues(id, hover.title.as_str()).unwrap_or(now),
                    _ => now,
                };
                let Ok(layout) = self.tip_renderer.layout_hover(
                    id,
                    view.revision,
                    view.updated,
                    shown,
                    view.body.card.as_ref().is_some_and(|card| card.art.is_some()),
                    hover,
                ) else {
                    return false;
                };
                Card::Hover(layout)
            }
            _ => return false,
        };
        let (width, height) = match &card {
            Card::Clock(card) => render::Renderer::measure_card(card),
            Card::Hover(card) => card.size,
        };
        let scale = self.scale();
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
            self.card_aim.record(cursor, now, scale);
        }
        self.card = Some(card);
        self.show_tip_at(x, y, width, height, swap);
        self.refresh_card_anim();
        true
    }

    /// Shows the tip popup and starts or continues its reveal. A `swap`
    /// replaces a shown popup at full opacity instead.
    pub(super) fn show_tip_at(&mut self, x: i32, y: i32, width: i32, height: i32, swap: bool) {
        let now = Instant::now();
        if swap {
            let animate = self.animations_enabled;
            self.tip_reveal
                .swap(self.tip, (x, y, self.edge), (width, height), self.dpi, now, animate);
        } else {
            let animate = self.animations_enabled;
            self.tip_reveal
                .present(self.tip, (x, y, self.edge), (width, height), self.dpi, now, animate);
        }
        if self.tip_reveal.active() {
            self.request_frame();
        }
    }

    /// Starts, restarts or stops the card's animation timer for its current
    /// state, redrawing the card once when it does.
    pub(super) fn refresh_card_anim(&mut self) {
        let now = Instant::now();
        let Some(Card::Hover(card)) = self.card.as_ref() else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), CARD_ANIM_TIMER);
            }
            return;
        };
        let animating = !self.held && card.animating(self.animations_enabled, now);
        unsafe {
            if animating {
                let ms = if self.animations_enabled {
                    CARD_ANIM_MS
                } else {
                    CARD_ANIM_REDUCED_MS
                };
                SetTimer(Some(self.hwnd), CARD_ANIM_TIMER, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), CARD_ANIM_TIMER);
            }
            let _ = InvalidateRect(Some(self.tip), None, false);
        }
    }

    /// Advances a visible card's animations. Only the card repaints, and only
    /// when the marquee or timeline actually moves.
    pub(super) fn step_card_anim(&mut self) {
        let now = Instant::now();
        let Some(Card::Hover(card)) = self.card.as_ref().filter(|_| !self.held) else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), CARD_ANIM_TIMER);
            }
            return;
        };
        let enabled = self.animations_enabled;
        let animating = card.animating(enabled, now);
        let redraw = card.should_redraw(enabled, now);
        unsafe {
            if redraw || !animating {
                let _ = InvalidateRect(Some(self.tip), None, false);
            }
            if !animating {
                let _ = KillTimer(Some(self.hwnd), CARD_ANIM_TIMER);
            }
        }
    }

    pub(super) fn over_card(&self, cursor: POINT) -> bool {
        let mut rect = RECT::default();
        self.card.is_some()
            && unsafe { IsWindowVisible(self.tip) }.as_bool()
            && unsafe { GetWindowRect(self.tip, &mut rect) }.is_ok()
            && (rect.left..rect.right).contains(&cursor.x)
            && (rect.top..rect.bottom).contains(&cursor.y)
    }

    pub(super) fn aiming_at_card(&self, now: Instant) -> bool {
        let Some(part) = self.card_part() else {
            return false;
        };
        let Some(anchor) = self.part_rect(part) else {
            return false;
        };
        let mut popup = RECT::default();
        unsafe { GetWindowRect(self.tip, &mut popup) }.is_ok()
            && self
                .card_aim
                .aiming_at_edge(now, anchor, popup, self.scale(), self.edge)
    }

    /// The pointer rests on `target`; its tooltip follows after a moment, or
    /// after a short pause while another hover popup is showing.
    pub(super) fn hover_tip(&mut self, target: Option<tray::Tip>) {
        let now = Instant::now();
        let over = target.is_some() || self.hover.is_some() || self.hover_part.is_some();
        let entry = self.hover_entry(now, over);
        // The open flyout already shows what the chevron's tooltip offers.
        let target = target.filter(|&t| !(t == tray::Tip::Chevron && self.flyout_open));
        // Beside an icon's menu, a tooltip would raise the dock's popups,
        // flyout included, above the menu. Steam's menu opens slowly, so a
        // small move after the right-click was enough to bury it.
        let target = target.filter(|t| !(matches!(t, tray::Tip::Flyout(_)) && self.flyout_menu.is_some()));
        // A shown tooltip still has to settle when the pointer reaches an
        // item with none of its own.
        let resting = self.tip_target == target
            && self.tip_pending.is_none_or(|pending| Some(pending) == target)
            && (target.is_some() || !self.tip_showing(now));
        if resting || self.held {
            return;
        }
        let Some(target) = target else {
            // A warm pause ends with the pointer: let the grace run instead.
            self.tip_pending = None;
            if entry.wait || over {
                self.hide_tip();
            } else if self.tip_showing(now) {
                // Keep it through the grace period, so a gap or a divider
                // between items does not cool the hover.
                self.tip_target = None;
                if let Some(ms) = self.hover_warmth.remaining_ms(now) {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIP_TIMER, ms, None);
                    }
                }
            }
            return;
        };
        if entry.wait {
            self.hide_tip();
            self.tip_target = Some(target);
            self.hide_windows();
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIP_TIMER, TIP_MS, None);
            }
            return;
        }
        // Warm: let the pointer rest a moment, so sweeping across the dock
        // does not flash a popup for every icon. The shown popup stays put.
        if entry.dwell && self.tip_pending != Some(target) {
            self.tip_pending = Some(target);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIP_TIMER, warmth::WARM_MS, None);
            }
        }
    }

    /// Fires the tooltip timer: finishes a warm pause, a cold wait, or a grace.
    pub(super) fn tip_timer(&mut self) {
        if let Some(target) = self.tip_pending.take() {
            // Any pointer move would have re-armed or cleared the pause, so
            // the pointer still rests on the item.
            if self.desktop_pill.is_some() {
                // The pill shares the popup and outranks a tooltip.
                self.hide_tip();
            }
            self.tip_target = Some(target);
            self.hide_windows();
            if !self.show_tip_with(true) {
                self.hide_tip();
            }
        } else if self.tip_target.is_some() {
            self.show_tip();
        } else if !cursor_pos().is_some_and(|cursor| self.over_card(cursor)) {
            // The pointer stayed away past the grace period.
            self.hide_tip();
        }
    }

    pub(super) fn hide_tip(&mut self) {
        self.tip_target = None;
        self.tip_pending = None;
        self.card = None;
        self.card_hover = None;
        self.card_aim.clear();
        self.desktop_pill = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), CARD_ANIM_TIMER);
            let _ = KillTimer(Some(self.hwnd), CARD_HIDE_TIMER);
            let _ = KillTimer(Some(self.hwnd), DESKTOP_TIMER);
            let _ = KillTimer(Some(self.hwnd), TIP_TIMER);
        }
        let now = Instant::now();
        let visible = unsafe { IsWindowVisible(self.tip) }.as_bool();
        if visible && self.tip_reveal.amount(now) > 0.0 {
            // Fade out over the pixels already drawn: no repaint needed.
            self.tip_reveal.hide(now);
            if !self.animations_enabled {
                self.tip_reveal.snap();
            }
            if self.tip_reveal.active() {
                self.request_frame();
                return;
            }
        }
        unsafe {
            let _ = ShowWindow(self.tip, SW_HIDE);
        }
        self.tip_reveal.reset(self.tip);
    }

    /// Shows the tooltip above what the pointer rests on.
    pub(super) fn show_tip(&mut self) -> bool {
        self.show_tip_with(false)
    }

    /// Shows the tooltip, swapping a shown one at full opacity when `swap`.
    fn show_tip_with(&mut self, swap: bool) -> bool {
        if matches!(self.tip_target, Some(tray::Tip::Status(_)))
            && self.visible
            && self.revealed
            && !self.suspended
            && !self.fullscreen
        {
            // Hovering wants fresh details, but not a read on every redraw.
            self.refresh_radios(status::RADIO_HOVER);
        }
        unsafe {
            // A warm pause still owns the timer until it fires.
            if self.tip_pending.is_none() {
                let _ = KillTimer(Some(self.hwnd), TIP_TIMER);
            }
        }
        if self.card_part().is_some() {
            return self.show_card(swap);
        }
        self.card = None;
        self.card_hover = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), CARD_ANIM_TIMER);
        }
        let (text, anchor) = match self.tip_target {
            Some(tray::Tip::Status(part)) => (
                self.status.tooltip_for(&self.radios, &self.status_items(part)),
                self.part_rect(part),
            ),
            Some(tray::Tip::Chevron) => ("Show hidden icons".to_string(), self.part_rect(logic::Part::Chevron)),
            Some(tray::Tip::Clock) => return false,
            // A section's buttons are their own label; the section's tooltip names the whole section.
            Some(tray::Tip::Plugin(_, index)) if index > 0 => return false,
            Some(tray::Tip::Plugin(id, index)) => (
                self.plugins
                    .view(id)
                    .map_or_else(String::new, |view| view.body.tooltip.as_str().to_owned()),
                self.part_rect(logic::Part::Plugin(id, index)),
            ),
            Some(tray::Tip::Inline(i)) => (
                self.inline
                    .get(i)
                    .map(|&i| self.tray[i].icon.tip.clone())
                    .unwrap_or_default(),
                self.part_rect(logic::Part::Tray(i)),
            ),
            Some(tray::Tip::Flyout(i)) => (
                self.hidden
                    .get(i)
                    .and_then(|&index| self.tray.get(index))
                    .map(|shown| shown.icon.tip.clone())
                    .unwrap_or_default(),
                self.cell_rect(&self.flyout_geometry(), self.flyout_window_rect(), i),
            ),
            None => return false,
        };
        let text = text.trim().to_string();
        let Some(anchor) = anchor.filter(|_| !text.is_empty()) else {
            return false;
        };
        let scale = self.scale();
        let info = self.window_monitor_info().unwrap_or_default();
        let gap = (6.0 * scale).round() as i32;
        let bounds = if self.edge.vertical() {
            info.rcWork
        } else {
            info.rcMonitor
        };
        let beside_dock = self.edge.vertical() && !matches!(self.tip_target, Some(tray::Tip::Flyout(_)));
        let wide = if beside_dock {
            self.side_popup_width(bounds, gap)
        } else {
            bounds.right - bounds.left - 2 * gap
        };
        let text_space = wide as f32 / scale - if beside_dock { 2.0 * render::TIP_PAD.0 } else { 0.0 };
        if beside_dock && text_space < 1.0 {
            self.hide_tip();
            return false;
        }
        let max_width = if self.edge.vertical() {
            text_space.max(1.0 / scale).min(TIP_MAX)
        } else {
            TIP_MAX
        };
        let Ok((width, height)) = self.tip_renderer.measure_tip(&text, max_width) else {
            return false;
        };
        let width = (width * scale).ceil() as i32;
        let height = (height * scale).ceil() as i32;
        let (width, height) = if beside_dock {
            (width.min(wide), height.min(bounds.bottom - bounds.top - 2 * gap))
        } else {
            (width, height)
        };
        if beside_dock && height <= 0 {
            self.hide_tip();
            return false;
        }
        let (x, y) = if !self.edge.vertical() {
            let x = ((anchor.left + anchor.right - width) / 2)
                .min(bounds.right - gap - width)
                .max(bounds.left + gap);
            (x, anchor.top - gap - height)
        } else if matches!(self.tip_target, Some(tray::Tip::Flyout(_))) {
            let x = ((anchor.left + anchor.right - width) / 2)
                .max(bounds.left + gap)
                .min(bounds.right - gap - width);
            let above = anchor.top - gap - height;
            let y = if above >= bounds.top + gap {
                above
            } else {
                (anchor.bottom + gap).min(bounds.bottom - gap - height)
            };
            (x, y)
        } else {
            self.popup_origin(anchor, width, height, gap, bounds)
        };
        self.tip_text = text;
        self.show_tip_at(x, y, width, height, swap);
        true
    }
}

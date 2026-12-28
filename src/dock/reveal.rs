//! A popup's reveal: a short fade with a small rise toward the dock, and a
//! slide when a warm popup moves to a new item. One type drives the tray
//! flyout, the window list and the desktop pill.

use super::*;

/// How far a popup starts from its rest position, in DIPs. Enough to read as
/// a settle without appearing to fly in from below.
const RISE: f32 = 10.0;

/// A warm swap sliding the popup from where it was to its new rest.
#[derive(Clone, Copy)]
struct Glide {
    tween: crate::motion::Tween,
    from: (i32, i32),
    to: (i32, i32),
}

impl Glide {
    fn new(now: Instant, from: (i32, i32), to: (i32, i32)) -> Self {
        Self {
            tween: crate::motion::Tween::new(now, 0.0, 1.0, crate::motion::QUICK, crate::motion::Curve::Enter),
            from,
            to,
        }
    }

    fn position(&self, now: Instant) -> (i32, i32) {
        let t = self.tween.value(now);
        let mix = |from: i32, to: i32| from + ((to - from) as f32 * t).round() as i32;
        (mix(self.from.0, self.to.0), mix(self.from.1, self.to.1))
    }

    fn done(&self, now: Instant) -> bool {
        self.tween.done(now)
    }
}

/// A reversible reveal, sampled from its own clock.
#[derive(Clone, Copy)]
pub(super) struct Reveal {
    amount: crate::motion::Tween,
    target: f32,
    /// A segment is still being stepped.
    running: bool,
    /// The alpha last given to the window, and whether it is layered now.
    alpha: u8,
    layered: bool,
    /// The popup's rest position, edge and size owner.
    rest: Option<(i32, i32, logic::Edge)>,
    /// A slide to a new rest after a warm swap.
    glide: Option<Glide>,
}

impl Default for Reveal {
    fn default() -> Self {
        Self {
            amount: crate::motion::Tween::rest(0.0),
            target: 0.0,
            running: false,
            alpha: 255,
            layered: false,
            rest: None,
            glide: None,
        }
    }
}

impl Reveal {
    pub fn amount(&self, now: Instant) -> f32 {
        self.amount.value(now)
    }

    pub fn active(&self) -> bool {
        self.running || self.glide.is_some()
    }

    pub fn done(&self, now: Instant) -> bool {
        self.amount.done(now) && self.glide.is_none_or(|glide| glide.done(now))
    }

    pub fn rest(&self) -> Option<(i32, i32, logic::Edge)> {
        self.rest
    }

    /// Stops stepping; callers hide or leave the popup.
    pub fn finish(&mut self) {
        self.running = false;
        self.glide = None;
    }

    /// Whether the reveal is on its way out.
    pub fn hiding(&self) -> bool {
        self.target == 0.0
    }

    /// Starts or continues a reveal at `rest`.
    pub fn show(&mut self, now: Instant, rest: (i32, i32, logic::Edge)) {
        self.rest = Some(rest);
        if self.target == 1.0 {
            return;
        }
        self.target = 1.0;
        self.running = true;
        self.amount
            .retarget(now, 1.0, crate::motion::BASE, crate::motion::Curve::Enter);
    }

    /// Starts or continues a hide from the amount showing.
    pub fn hide(&mut self, now: Instant) {
        if self.target == 0.0 {
            return;
        }
        self.target = 0.0;
        self.running = true;
        self.glide = None;
        self.amount
            .retarget(now, 0.0, crate::motion::QUICK, crate::motion::Curve::Exit);
    }

    /// Turns a hide that is still fading back into a show. True if there was
    /// one: a popup already hidden stays as it is.
    pub fn cancel_hide(&mut self, now: Instant) -> bool {
        let Some(rest) = self.rest.filter(|_| self.running && self.hiding()) else {
            return false;
        };
        self.show(now, rest);
        true
    }

    /// Ends the reveal where it is heading at once.
    pub fn snap(&mut self) {
        self.amount.snap();
        self.running = false;
        self.glide = None;
    }

    /// A tooltip or card is taking the popup: drop the reveal and restore
    /// full alpha, so the next use starts plainly.
    pub fn reset(&mut self, hwnd: HWND) {
        self.target = 0.0;
        self.running = false;
        self.amount.jump(0.0);
        self.glide = None;
        self.alpha = 255;
        self.layered = false;
        clear_alpha(hwnd);
    }

    /// Shows `hwnd` at rest, fully and without a reveal: it replaces a popup
    /// that was already showing.
    pub fn swap(
        &mut self,
        hwnd: HWND,
        rest: (i32, i32, logic::Edge),
        (width, height): (i32, i32),
        dpi: u32,
        now: Instant,
        animate: bool,
    ) {
        let from = self.on_screen(dpi, now);
        self.settle_shown(rest);
        clear_alpha(hwnd);
        self.start_glide(now, from, (rest.0, rest.1), animate);
        let (x, y) = self.position(dpi, now).unwrap_or((rest.0, rest.1));
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// Ends any reveal at `rest`, fully shown.
    fn settle_shown(&mut self, rest: (i32, i32, logic::Edge)) {
        self.rest = Some(rest);
        self.target = 1.0;
        self.running = false;
        self.amount.jump(1.0);
        self.glide = None;
        self.alpha = 255;
        self.layered = false;
    }

    /// Slides from `from` to `rest` unless motion is reduced or there is
    /// nowhere to go. A new glide continues from the position showing.
    fn start_glide(&mut self, now: Instant, from: Option<(i32, i32)>, rest: (i32, i32), animate: bool) {
        if animate
            && let Some(from) = from
            && from != rest
        {
            self.glide = Some(Glide::new(now, from, rest));
        }
    }

    /// Shows `hwnd` above other topmost windows at `rest` and starts or
    /// continues its reveal. The alpha is set before the window shows, so a
    /// popup never shows a frame at full opacity.
    pub fn present(
        &mut self,
        hwnd: HWND,
        rest: (i32, i32, logic::Edge),
        (width, height): (i32, i32),
        dpi: u32,
        now: Instant,
        animate: bool,
    ) {
        self.show(now, rest);
        if !animate {
            self.snap();
        }
        self.apply_alpha(hwnd, now);
        let (x, y) = self.position(dpi, now).unwrap_or((rest.0, rest.1));
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// Moves the popup to its rest place less the rise left, and sets its
    /// alpha. Hit tests stay on the rest geometry: only the window moves.
    pub fn apply(&mut self, hwnd: HWND, dpi: u32, now: Instant) {
        if let Some((x, y)) = self.position(dpi, now) {
            unsafe {
                let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        if self.glide.is_some_and(|glide| glide.done(now)) {
            self.glide = None;
        }
        self.apply_alpha(hwnd, now);
    }

    /// Where the window shows now, if it shows at all. Only a popup on
    /// screen glides; a hidden one appears at its new rest.
    fn on_screen(&self, dpi: u32, now: Instant) -> Option<(i32, i32)> {
        (self.amount(now) > 0.0).then(|| self.position(dpi, now)).flatten()
    }

    /// Where the window sits now. A hide only fades: it keeps the popup at rest.
    fn position(&self, dpi: u32, now: Instant) -> Option<(i32, i32)> {
        if let Some(glide) = self.glide {
            return Some(glide.position(now));
        }
        let (x, y, edge) = self.rest?;
        let (dx, dy) = if self.hiding() {
            (0, 0)
        } else {
            offset(self.amount(now), dpi, edge)
        };
        Some((x + dx, y + dy))
    }

    fn apply_alpha(&mut self, hwnd: HWND, now: Instant) {
        let amount = self.amount(now);
        let alpha = (255.0 * amount.clamp(0.0, 1.0)).round() as u8;
        if self.amount.done(now) {
            // A shown window draws plainly again. A hidden one keeps its last
            // alpha until it is hidden and reset, so it never flashes.
            if self.target == 1.0 {
                clear_alpha(hwnd);
                self.alpha = 255;
                self.layered = false;
            }
        } else if alpha != self.alpha || !self.layered {
            set_alpha(hwnd, amount);
            self.alpha = alpha;
            self.layered = true;
        }
    }
}

impl State {
    /// Steps every popup reveal. Returns whether any still needs frames.
    pub(super) fn step_reveals(&mut self, now: Instant) -> bool {
        let mut moving = false;

        if self.flyout_reveal.active() {
            self.flyout_reveal.apply(self.flyout, self.dpi, now);
            if self.flyout_reveal.done(now) {
                let hiding = self.flyout_reveal.hiding();
                self.flyout_reveal.finish();
                if hiding {
                    self.finish_close_flyout();
                }
            } else {
                moving = true;
            }
        }

        if self.windows_reveal.active() {
            self.windows_reveal.apply(self.windows, self.dpi, now);
            self.thumbnails.place(self.dpi);
            if self.windows_reveal.done(now) {
                let hiding = self.windows_reveal.hiding();
                self.windows_reveal.finish();
                if hiding {
                    self.hide_windows();
                }
            } else {
                moving = true;
            }
        }

        if self.tip_reveal.active() {
            self.tip_reveal.apply(self.tip, self.dpi, now);
            if self.tip_reveal.done(now) {
                let hiding = self.tip_reveal.hiding();
                if hiding {
                    unsafe {
                        let _ = ShowWindow(self.tip, SW_HIDE);
                    }
                    self.tip_reveal.reset(self.tip);
                } else {
                    self.tip_reveal.finish();
                }
            } else {
                moving = true;
            }
        }

        moving
    }
}

fn set_alpha(hwnd: HWND, amount: f32) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let plain = style & WS_EX_LAYERED.0 as isize == 0;
        if plain {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED.0 as isize);
        }
        let alpha = (255.0 * amount.clamp(0.0, 1.0)).round() as u8;
        crate::flicker_log::note(
            crate::flicker_log::Event::PopupAlpha,
            [
                crate::flicker_log::handle(hwnd),
                i32::from(alpha),
                i32::from(plain),
                0,
                0,
            ],
        );
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

/// Restores full alpha and drops the layered style once a reveal settles.
fn clear_alpha(hwnd: HWND) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if style & WS_EX_LAYERED.0 as isize != 0 {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !(WS_EX_LAYERED.0 as isize));
            crate::flicker_log::note(
                crate::flicker_log::Event::PopupPlain,
                [crate::flicker_log::handle(hwnd), 0, 0, 0, 0],
            );
        }
    }
}

/// How far the popup sits from rest for `amount`, in physical pixels.
fn rise(amount: f32, dpi: u32) -> i32 {
    ((1.0 - amount.clamp(0.0, 1.0)) * RISE * (dpi as f32 / 96.0)).round() as i32
}

fn offset(amount: f32, dpi: u32, edge: logic::Edge) -> (i32, i32) {
    let distance = rise(amount, dpi);
    match edge {
        logic::Edge::Bottom => (0, distance),
        logic::Edge::Left => (-distance, 0),
        logic::Edge::Right => (distance, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rise_settles_at_rest_and_scales_with_dpi() {
        assert_eq!(rise(1.0, 96), 0);
        assert_eq!(rise(0.0, 96), 10);
        assert_eq!(rise(0.0, 192), 20);
        assert_eq!(rise(2.0, 96), 0);
        assert_eq!(rise(-1.0, 96), 10);
        assert!(rise(0.5, 96) > 4 && rise(0.5, 96) < rise(0.0, 96));
    }

    #[test]
    fn the_rise_stays_on_the_icon_centerline_for_side_docks() {
        assert_eq!(offset(0.0, 96, logic::Edge::Bottom), (0, 10));
        assert_eq!(offset(0.0, 96, logic::Edge::Left), (-10, 0));
        assert_eq!(offset(0.0, 96, logic::Edge::Right), (10, 0));
        assert_eq!(offset(1.0, 96, logic::Edge::Left), (0, 0));
        assert_eq!(offset(0.0, 192, logic::Edge::Right), (20, 0));
    }

    #[test]
    fn a_hide_is_quicker_than_a_show_and_reverses_from_where_it_is() {
        let now = Instant::now();
        let mut reveal = Reveal::default();
        reveal.show(now, (0, 0, logic::Edge::Bottom));
        let middle = now + crate::motion::BASE / 2;
        let shown = reveal.amount(middle);
        assert!(shown > 0.0 && shown < 1.0);
        reveal.hide(middle);
        assert_eq!(reveal.amount(middle), shown);
        assert!(reveal.hiding());
        assert!(reveal.active());
        assert!(reveal.done(middle + crate::motion::QUICK));
        reveal.show(middle + crate::motion::QUICK, (0, 0, logic::Edge::Bottom));
        assert!(!reveal.hiding());
    }

    #[test]
    fn only_a_hide_still_fading_can_be_cancelled() {
        let now = Instant::now();
        let rest = (0, 0, logic::Edge::Bottom);
        let mut reveal = Reveal::default();
        reveal.settle_shown(rest);
        reveal.hide(now);
        let middle = now + crate::motion::QUICK / 2;
        assert!(reveal.cancel_hide(middle));
        assert!(!reveal.hiding());
        assert!(reveal.active());
        // Once the popup is hidden there is nothing to bring back: a reveal
        // begun here would run unseen, and count as a popup that shows.
        reveal.hide(middle);
        reveal.finish();
        reveal.reset(HWND::default());
        let later = middle + crate::motion::QUICK;
        assert!(!reveal.cancel_hide(later));
        assert!(!reveal.active());
        assert_eq!(reveal.amount(later + crate::motion::BASE), 0.0);
    }

    #[test]
    fn a_swap_lands_full_without_frames() {
        let now = Instant::now();
        let mut reveal = Reveal::default();
        reveal.show(now, (0, 0, logic::Edge::Bottom));
        let rest = (10, 20, logic::Edge::Left);
        reveal.settle_shown(rest);
        assert_eq!(reveal.amount(now), 1.0);
        assert!(!reveal.active());
        assert!(!reveal.hiding());
        assert_eq!(reveal.rest(), Some(rest));
        // It can still hide from there, as a popup leaving the dock does.
        reveal.hide(now);
        assert!(reveal.hiding());
        assert!(reveal.active());
    }

    #[test]
    fn a_snap_lands_on_the_target_without_frames() {
        let now = Instant::now();
        let mut reveal = Reveal::default();
        reveal.show(now, (0, 0, logic::Edge::Bottom));
        reveal.snap();
        assert!(!reveal.active());
        assert_eq!(reveal.amount(now), 1.0);
    }

    #[test]
    fn a_glide_slides_to_the_new_rest_over_quick() {
        let now = Instant::now();
        let mut reveal = Reveal::default();
        reveal.settle_shown((0, 100, logic::Edge::Bottom));
        let from = reveal.position(96, now).unwrap();
        assert_eq!(from, (0, 100));
        reveal.settle_shown((200, 100, logic::Edge::Bottom));
        reveal.start_glide(now, Some(from), (200, 100), true);
        assert!(reveal.active());
        let middle = now + crate::motion::QUICK / 2;
        let (x, y) = reveal.position(96, middle).unwrap();
        assert!(x > 0 && x < 200, "{x}");
        assert_eq!(y, 100);
        assert!(!reveal.done(middle));
        assert_eq!(reveal.position(96, now + crate::motion::QUICK), Some((200, 100)));
    }

    #[test]
    fn a_glide_can_be_retargeted_from_where_it_is() {
        let now = Instant::now();
        let mut glide = Glide::new(now, (0, 0), (100, 40));
        let middle = now + crate::motion::QUICK / 2;
        let shown = glide.position(middle);
        assert!(shown.0 > 0 && shown.0 < 100);
        // A new target continues from the position showing, not the old rest.
        glide = Glide::new(middle, shown, (200, 0));
        assert_eq!(glide.position(middle), shown);
        assert_eq!(glide.position(middle + crate::motion::QUICK), (200, 0));
        assert!(glide.done(middle + crate::motion::QUICK));
    }

    #[test]
    fn a_hidden_popup_swaps_in_at_its_rest() {
        let now = Instant::now();
        let mut reveal = Reveal::default();
        reveal.settle_shown((0, 0, logic::Edge::Bottom));
        assert_eq!(reveal.on_screen(96, now), Some((0, 0)));
        reveal.amount.jump(0.0);
        assert_eq!(reveal.on_screen(96, now), None);
    }

    #[test]
    fn reduced_motion_or_no_move_starts_no_glide() {
        let now = Instant::now();
        let mut reveal = Reveal::default();
        reveal.settle_shown((0, 0, logic::Edge::Bottom));
        reveal.start_glide(now, Some((10, 10)), (20, 20), false);
        assert!(!reveal.active());
        reveal.start_glide(now, Some((20, 20)), (20, 20), true);
        assert!(!reveal.active());
    }
}

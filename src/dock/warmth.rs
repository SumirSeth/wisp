//! Warm hover: once a popup shows, the next one swaps in after a short pause
//! for a moment, as on the macOS Dock or the Windows taskbar.

use super::*;

/// How long a shown popup keeps the next one warm after the pointer leaves
/// its item. Long enough to cross padding or a divider, short enough that
/// leaving the dock cools.
pub(super) const GRACE: Duration = Duration::from_millis(300);

/// How long a warm popup waits on a new item before swapping to it, so
/// sweeping across the dock does not flash one popup per icon.
pub(super) const WARM_MS: u32 = 80;

/// What a hover popup does when the pointer reaches a new item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    /// Wait the hover delay before showing.
    pub wait: bool,
    /// Rest briefly before swapping, so a sweep does not flash.
    pub dwell: bool,
}

/// The last instant a hovered item had a popup showing, so a quick move to
/// the next item can reuse it instead of fading out and in again.
#[derive(Default)]
pub(super) struct Warmth {
    last: Option<Instant>,
}

impl Warmth {
    /// Samples the pointer at `now`, with `over` telling whether it rests on a
    /// hoverable item and `showing` whether a popup is up for it. A popup that
    /// stays under the pointer stays warm; one left behind cools after
    /// [`GRACE`].
    pub fn entry(&mut self, now: Instant, over: bool, showing: bool) -> Entry {
        if over && showing {
            self.last = Some(now);
        }
        let warm = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) <= GRACE);
        Entry {
            wait: !warm,
            dwell: warm,
        }
    }

    /// The grace left, for a timer that hides a popup the pointer left.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        GRACE.checked_sub(now.saturating_duration_since(self.last?))
    }

    /// The grace left in whole milliseconds, at least 1 so a timer armed now
    /// still fires.
    pub fn remaining_ms(&self, now: Instant) -> Option<u32> {
        let left = self.remaining(now)?;
        Some(u32::try_from(left.as_millis()).unwrap_or(u32::MAX).max(1))
    }

    /// Forgets the warmth, when the dock or its popups close.
    pub fn clear(&mut self) {
        self.last = None;
    }
}

impl State {
    /// Samples the warmth for the pointer at `now`, with `over` telling
    /// whether it rests on a hoverable item.
    pub(super) fn hover_entry(&mut self, now: Instant, over: bool) -> Entry {
        let showing = self.tip_showing(now) || self.windows_showing(now);
        // A warm pause counts as still on the pointer: the old popup stays up
        // while the pointer sweeps, so the warmth should not cool mid-sweep.
        let sweeping = self.tip_pending.is_some() || self.windows_pending.is_some();
        self.hover_warmth.entry(now, over || sweeping, showing)
    }

    /// Whether a tooltip or card is up for the pointer's target.
    pub(super) fn tip_showing(&self, now: Instant) -> bool {
        self.tip_target.is_some() && self.tip_reveal.amount(now) > 0.0
    }

    /// Whether the window list is up.
    pub(super) fn windows_showing(&self, now: Instant) -> bool {
        self.windows_slot.is_some() && self.windows_reveal.amount(now) > 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn a_cold_start_waits() {
        let start = Instant::now();
        let mut warmth = Warmth::default();
        assert_eq!(
            warmth.entry(start, true, false),
            Entry {
                wait: true,
                dwell: false
            }
        );
    }

    #[test]
    fn a_shown_popup_keeps_the_next_one_warm() {
        let start = Instant::now();
        let mut warmth = Warmth::default();
        warmth.entry(start, true, false);
        // The popup has shown while the pointer rests on the item.
        assert_eq!(
            warmth.entry(at(start, 2000), true, true),
            Entry {
                wait: false,
                dwell: true
            }
        );
        // The next item swaps after a short pause.
        assert_eq!(
            warmth.entry(at(start, 2010), true, true),
            Entry {
                wait: false,
                dwell: true
            }
        );
    }

    #[test]
    fn a_popup_left_behind_cools_after_the_grace() {
        let start = Instant::now();
        let mut warmth = Warmth::default();
        warmth.entry(start, true, true);
        // The pointer is gone, and nothing samples the warmth again.
        let late = at(start, 1000) + GRACE + Duration::from_millis(1);
        assert!(warmth.entry(late, false, true).wait);
    }

    #[test]
    fn crossing_a_gap_within_the_grace_stays_warm() {
        let start = Instant::now();
        let mut warmth = Warmth::default();
        warmth.entry(at(start, 1000), true, true);
        // The pointer crosses a gap: no item, and the popup is still up.
        assert!(!warmth.entry(at(start, 1100), false, true).wait);
        assert!(!warmth.entry(at(start, 1200), false, true).wait);
        // It reaches the next item before the grace runs out.
        assert!(!warmth.entry(at(start, 1290), true, true).wait);
    }

    #[test]
    fn waiting_past_the_grace_cools_the_hover() {
        let start = Instant::now();
        let mut warmth = Warmth::default();
        warmth.entry(at(start, 1000), true, true);
        let late = at(start, 1000) + GRACE + Duration::from_millis(1);
        assert!(warmth.entry(late, true, false).wait);
        assert_eq!(warmth.remaining(late), None);
        assert_eq!(warmth.remaining_ms(late), None);
    }

    #[test]
    fn the_remaining_grace_shrinks_to_nothing() {
        let start = Instant::now();
        let mut warmth = Warmth::default();
        warmth.entry(start, true, true);
        assert_eq!(warmth.remaining(start), Some(GRACE));
        assert_eq!(warmth.remaining_ms(start + Duration::from_millis(100)), Some(200));
        // A timer armed at the last instant still gets a millisecond.
        assert_eq!(warmth.remaining_ms(start + GRACE), Some(1));
    }
}

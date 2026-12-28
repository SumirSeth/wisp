//! When the frame being drawn will be on screen.
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// The screen refresh the frame being drawn is for. Animations placed by it
/// move in even steps: the time the code happens to run varies by a
/// millisecond or two from frame to frame, and a refresh does not.
pub fn shown_at() -> Instant {
    let now = Instant::now();
    now + until_refresh().unwrap_or_default()
}

fn until_refresh() -> Option<Duration> {
    let (ticks, refresh, period, frequency) = clock()?;
    let left = ticks_until(ticks, refresh, period)?;
    Some(Duration::from_secs_f64(left as f64 / frequency.max(1) as f64))
}

/// Now, one refresh, and the time from one refresh to the next, in ticks,
/// with the ticks in a second.
fn clock() -> Option<(i64, i64, i64, i64)> {
    let mut info = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    let (mut ticks, mut frequency) = (0, 0);
    unsafe {
        DwmGetCompositionTimingInfo(HWND::default(), &mut info).ok()?;
        QueryPerformanceCounter(&mut ticks).ok()?;
        QueryPerformanceFrequency(&mut frequency).ok()?;
    }
    Some((ticks, info.qpcVBlank as i64, info.qpcRefreshPeriod as i64, frequency))
}

/// The time from one refresh to the next, in performance counter ticks.
#[cfg(feature = "nightly")]
pub fn refresh_ticks() -> Option<i64> {
    clock().map(|(_, _, period, _)| period)
}

/// Waits for a refresh and a little past it. Windows takes up each window's
/// look as a frame begins, within a millisecond of a refresh: of two calls
/// either side of that, the screen shows the first without the second for a
/// frame. Calls made right after this are taken up together.
pub fn past_refresh() {
    if unsafe { DwmFlush() }.is_err() {
        return;
    }
    let Some((mut ticks, _, period, frequency)) = clock() else {
        return;
    };
    // A third of the way to the next refresh, and 2 ms at most.
    let until = ticks + (period / 3).min(frequency / 500);
    while ticks < until && unsafe { QueryPerformanceCounter(&mut ticks) }.is_ok() {
        std::hint::spin_loop();
    }
}

/// Ticks from `now` to the first refresh after it, given any one refresh.
fn ticks_until(now: i64, refresh: i64, period: i64) -> Option<i64> {
    (period > 0).then(|| period - (now - refresh).rem_euclid(period))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_refresh_follows_from_any_other() {
        for refresh in [1000, 1700, 300] {
            assert_eq!(ticks_until(1010, refresh, 70), ticks_until(1010, 1000, 70), "{refresh}");
        }
        assert_eq!(ticks_until(1010, 1000, 70), Some(60));
        assert_eq!(ticks_until(1000, 1000, 70), Some(70));
        assert_eq!(ticks_until(1000, 1000, 0), None);
    }
}

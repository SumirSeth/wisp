//! The clock's hover card, a month and the time elsewhere, and its focus timer.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    GetDateFormatEx, GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK, LOCALE_SSHORTESTDAYNAME1, TIME_NOSECONDS,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{PCWSTR, w};

/// Each scroll notch on the clock adds or takes away this many minutes.
pub const TIMER_STEP_MINUTES: u64 = 5;
/// The longest timer, in minutes.
pub const TIMER_MAX_MINUTES: u64 = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day {
    pub day: u16,
    /// False for the days of the months before and after, which fill the
    /// first and last weeks.
    pub current: bool,
    pub today: bool,
}

/// What the card shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// "December 2026".
    pub title: String,
    /// "Week 50".
    pub week: String,
    /// The weekday headings, in the order the grid's columns run.
    pub weekdays: [String; 7],
    pub days: Vec<Day>,
    /// The city as written in the config, its time, and how far it is from here.
    pub zones: Vec<(String, String, String)>,
    /// "Focus timer" and when it ends, while one runs.
    pub timer: Option<(String, String)>,
}

/// The card for now, with `zones` looked up by city.
pub fn card(zones: &[String], timer_end: Option<SYSTEMTIME>) -> Card {
    let now = unsafe { GetLocalTime() };
    let first = first_weekday();
    let weekdays = std::array::from_fn(|column| weekday_name((first as usize + column) % 7));
    Card {
        title: date_text(&now, w!("MMMM yyyy")).unwrap_or_else(|| format!("{}-{:02}", now.wYear, now.wMonth)),
        week: format!("Week {}", iso_week(now.wYear, now.wMonth, now.wDay)),
        weekdays,
        days: month(now.wYear, now.wMonth, now.wDay, first),
        zones: zones
            .iter()
            .filter_map(|name| {
                let (zone, _) = *crate::commands::time::find(name).first()?;
                let clock = crate::commands::time::in_zone(zone)?;
                Some((name.trim().to_string(), clock.time(), offset(clock.ahead)))
            })
            .collect(),
        timer: timer_end.map(|end| ("Focus timer".to_string(), format!("ends {}", time_text(&end)))),
    }
}

/// The month's days in weeks that start on `first` (0 is Sunday, as in
/// `SYSTEMTIME`), padded with the neighbouring months' days.
pub fn month(year: u16, month: u16, today: u16, first: u16) -> Vec<Day> {
    let lead = (weekday(year, month, 1) + 7 - first % 7) % 7;
    let (before_year, before_month) = if month == 1 { (year - 1, 12) } else { (year, month - 1) };
    let before = days_in(before_year, before_month);
    let mut days: Vec<Day> = (0..lead)
        .map(|i| Day {
            day: before - lead + 1 + i,
            current: false,
            today: false,
        })
        .collect();
    days.extend((1..=days_in(year, month)).map(|day| Day {
        day,
        current: true,
        today: day == today,
    }));
    let mut next = 1;
    while !days.len().is_multiple_of(7) {
        days.push(Day {
            day: next,
            current: false,
            today: false,
        });
        next += 1;
    }
    days
}

pub fn days_in(year: u16, month: u16) -> u16 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 0 is Sunday.
pub fn weekday(year: u16, month: u16, day: u16) -> u16 {
    const OFFSETS: [u16; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let year = if month < 3 { year - 1 } else { year };
    (year + year / 4 - year / 100 + year / 400 + OFFSETS[month as usize - 1] + day) % 7
}

/// The ISO 8601 week, which starts on Monday and belongs to the year its
/// Thursday falls in.
pub fn iso_week(year: u16, month: u16, day: u16) -> u16 {
    let ordinal = |year: u16, month: u16, day: u16| (1..month).map(|m| days_in(year, m)).sum::<u16>() + day;
    let iso_weekday = (weekday(year, month, day) + 6) % 7 + 1;
    let week = (ordinal(year, month, day) + 10 - iso_weekday) / 7;
    let weeks_in = |year: u16| {
        let jan1 = weekday(year, 1, 1);
        let leap = days_in(year, 2) == 29;
        if jan1 == 4 || (leap && jan1 == 3) { 53 } else { 52 }
    };
    if week == 0 {
        weeks_in(year - 1)
    } else if week > weeks_in(year) {
        1
    } else {
        week
    }
}

/// "+3:30", "−10:30", or "same time".
pub fn offset(ahead: i64) -> String {
    if ahead == 0 {
        return "same time".to_string();
    }
    let minutes = ahead.unsigned_abs();
    let sign = if ahead > 0 { '+' } else { '\u{2212}' };
    format!("{sign}{}:{:02}", minutes / 60, minutes % 60)
}

/// The time left after `notches` of the wheel: each moves the end by one
/// step, so a running timer keeps the time already done. Zero ends it.
pub fn step_timer(remaining_secs: u64, notches: i32) -> u64 {
    let step = (TIMER_STEP_MINUTES * 60) as i64;
    let max = (TIMER_MAX_MINUTES * 60) as i64;
    (remaining_secs as i64 + notches as i64 * step).clamp(0, max) as u64
}

/// Seconds left, shown as "24:12", or "1:05:00" from an hour up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Countdown(pub u64);

impl std::fmt::Display for Countdown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (h, m, s) = (self.0 / 3600, self.0 / 60 % 60, self.0 % 60);
        if h > 0 {
            write!(f, "{h}:{m:02}:{s:02}")
        } else {
            write!(f, "{m:02}:{s:02}")
        }
    }
}

/// The first day of the week in the user's settings, as in `SYSTEMTIME`.
fn first_weekday() -> u16 {
    let mut buffer = [0u16; 4];
    let len = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK, Some(&mut buffer)) };
    // The locale counts from Monday.
    match (len > 1).then(|| buffer[0].wrapping_sub(b'0' as u16)) {
        Some(monday_based @ 0..=6) => (monday_based + 1) % 7,
        _ => 1,
    }
}

/// The shortest name of a day, 0 being Sunday: "Su", or "M" in some languages.
fn weekday_name(day: usize) -> String {
    const ENGLISH: [&str; 7] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
    // The locale's list starts on Monday.
    let item = LOCALE_SSHORTESTDAYNAME1 + ((day + 6) % 7) as u32;
    let mut buffer = [0u16; 16];
    let len = unsafe { GetLocaleInfoEx(PCWSTR::null(), item, Some(&mut buffer)) };
    if len > 1 {
        String::from_utf16_lossy(&buffer[..len as usize - 1])
    } else {
        ENGLISH[day].to_string()
    }
}

fn date_text(time: &SYSTEMTIME, format: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 64];
    let len = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            Default::default(),
            Some(time),
            format,
            Some(&mut buffer),
            PCWSTR::null(),
        )
    };
    (len > 1).then(|| String::from_utf16_lossy(&buffer[..len as usize - 1]))
}

fn time_text(time: &SYSTEMTIME) -> String {
    let mut buffer = [0u16; 64];
    let len = unsafe {
        windows::Win32::Globalization::GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            Some(time),
            PCWSTR::null(),
            Some(&mut buffer),
        )
    };
    if len > 1 {
        String::from_utf16_lossy(&buffer[..len as usize - 1])
    } else {
        format!("{:02}:{:02}", time.wHour, time.wMinute)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn december_2026_starts_on_a_tuesday() {
        assert_eq!(weekday(2026, 12, 1), 2);
        assert_eq!(weekday(2026, 12, 10), 4);
        assert_eq!(weekday(2000, 2, 29), 2);
        assert_eq!(weekday(2024, 1, 1), 1);
    }

    #[test]
    fn pads_the_month_into_whole_weeks() {
        // Monday first: 30 November leads, 1 to 3 January trail.
        let days = month(2026, 12, 10, 1);
        assert_eq!(days.len(), 35);
        assert_eq!(
            days[0],
            Day {
                day: 30,
                current: false,
                today: false
            }
        );
        assert_eq!(
            days[1],
            Day {
                day: 1,
                current: true,
                today: false
            }
        );
        assert!(days[10].today && days[10].day == 10);
        assert_eq!(
            days[34],
            Day {
                day: 3,
                current: false,
                today: false
            }
        );
        // Sunday first: two November days lead.
        let days = month(2026, 12, 10, 0);
        assert_eq!((days[0].day, days[1].day, days[2].day), (29, 30, 1));
        // February 2026 fills exactly four weeks from Sunday.
        assert_eq!(month(2026, 2, 1, 0).len(), 28);
        // January takes its lead from the December before.
        assert_eq!(month(2027, 1, 1, 1)[0].day, 28);
    }

    #[test]
    fn numbers_weeks_like_iso_8601() {
        assert_eq!(iso_week(2026, 12, 10), 50);
        assert_eq!(iso_week(2026, 1, 1), 1);
        // 1 January 2027 is a Friday, still in 2026's last week.
        assert_eq!(iso_week(2027, 1, 1), 53);
        assert_eq!(iso_week(2024, 12, 30), 1);
        assert_eq!(iso_week(2021, 1, 3), 53);
    }

    #[test]
    fn writes_offsets_with_a_true_minus() {
        assert_eq!(offset(210), "+3:30");
        assert_eq!(offset(-630), "\u{2212}10:30");
        assert_eq!(offset(0), "same time");
    }

    #[test]
    fn moves_the_timer_in_five_minutes() {
        assert_eq!(step_timer(0, 1), 300);
        assert_eq!(step_timer(0, 5), 1500);
        // A running timer moves by whole steps and keeps its seconds.
        assert_eq!(step_timer(24 * 60 + 12, 1), 29 * 60 + 12);
        assert_eq!(step_timer(24 * 60 + 12, -1), 19 * 60 + 12);
        assert_eq!(step_timer(200, -1), 0);
        assert_eq!(step_timer(0, -3), 0);
        assert_eq!(step_timer(0, 100), TIMER_MAX_MINUTES * 60);
    }

    #[test]
    fn counts_down_in_minutes_then_hours() {
        assert_eq!(Countdown(24 * 60 + 12).to_string(), "24:12");
        assert_eq!(Countdown(59).to_string(), "00:59");
        assert_eq!(Countdown(3900).to_string(), "1:05:00");
    }
}

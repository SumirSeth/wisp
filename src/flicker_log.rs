//! What the dock and launcher windows last did, kept in memory by Wisp
//! Nightly so that a flicker someone saw can be explained afterwards.
//!
//! An entry is a time, a kind and five numbers: sizes, places, flags and
//! durations. No window title, app name, song, query or path can reach it.
//!
//! Only `nightly` builds keep the log. In every other build `note` is empty
//! and the rest is not compiled.

use std::path::{Path, PathBuf};

/// Whether this build keeps the log.
pub const ON: bool = cfg!(feature = "nightly");

/// The saved log's file, in the data folder.
pub const FILE: &str = "flicker-log.txt";

/// The surface an entry is about.
pub const DOCK: i32 = 0;
pub const LAUNCHER: i32 = 1;

/// What happened. `fields` names the numbers each kind carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Event {
    /// The window the dock and launcher share moved, resized, showed, hid or
    /// changed its place in the stack.
    Window,
    /// A tooltip, window list or flyout did.
    Popup,
    /// The dock drew a frame of its own.
    DockPaint,
    /// The launcher drew a frame, with the dock's row in it while it shows.
    LauncherPaint,
    /// Windows took a surface's render target: that frame was not drawn.
    TargetLost,
    TargetMade,
    /// The dock was busy and the launcher's frame waited for it.
    FrameHeld,
    /// The dock was busy and its row was left out of a frame.
    RowSkipped,
    /// A frame came later than one and a half refreshes after the last.
    #[cfg_attr(not(feature = "nightly"), allow(dead_code))]
    LateFrame,
    /// The clock that places animations went back.
    ClockBack,
    Glide,
    GlideEnd,
    Slide,
    SlideEnd,
    Morph,
    MorphEnd,
    /// The dock lent its window to the launcher, or took it back.
    Suspend,
    Resume,
    /// A surface's material was set.
    Backdrop,
    /// A surface's blur was redone.
    Blur,
    GlassPause,
    GlassResume,
    /// Another window came to the front.
    Foreground,
    /// A popup's fade set its opacity, or ended and dropped it.
    PopupAlpha,
    PopupPlain,
    /// The dock placed its window.
    Place,
}

/// Notes one thing that happened. Costs nothing outside `nightly` builds.
#[inline(always)]
pub fn note(event: Event, values: [i32; 5]) {
    #[cfg(feature = "nightly")]
    kept::push(event, values);
    #[cfg(not(feature = "nightly"))]
    let _ = (event, values);
}

/// A time to measure from with `micros_since`. Zero outside `nightly` builds.
#[inline(always)]
pub fn ticks() -> i64 {
    #[cfg(feature = "nightly")]
    return kept::ticks();
    #[cfg(not(feature = "nightly"))]
    0
}

/// Microseconds from `ticks()` until now.
#[inline(always)]
pub fn micros_since(from: i64) -> i32 {
    #[cfg(feature = "nightly")]
    return kept::micros(kept::ticks() - from);
    #[cfg(not(feature = "nightly"))]
    {
        let _ = from;
        0
    }
}

/// Notes a window's WM_WINDOWPOSCHANGED. `popup` is the dock's number for
/// one of its popups, or `None` for the window the dock and launcher share.
///
/// # Safety
/// `lparam` must be that message's: it points at a `WINDOWPOS`.
#[inline(always)]
pub unsafe fn moved(popup: Option<i32>, lparam: windows::Win32::Foundation::LPARAM) {
    if !ON {
        return;
    }
    let at = unsafe { &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::WINDOWPOS) };
    let flags = at.flags.0 as i32;
    match popup {
        Some(which) => note(
            Event::Popup,
            [which, flags, at.x, at.y, (at.cx << 16) | (at.cy & 0xffff)],
        ),
        None => note(Event::Window, [flags, at.x, at.y, at.cx, at.cy]),
    }
}

/// Notes a frame that came late: more than one and a half refreshes after
/// the one before it, in a run of frames.
#[inline(always)]
pub fn frame() {
    #[cfg(feature = "nightly")]
    kept::frame();
}

/// A window handle as a number, to tell one window from another.
#[inline(always)]
pub fn handle(hwnd: windows::Win32::Foundation::HWND) -> i32 {
    hwnd.0 as usize as i32
}

/// Whether a frame `gap` after the last one is late for a screen that
/// refreshes every `refresh`. A longer wait than eight refreshes is a pause
/// between two animations.
#[cfg(any(test, feature = "nightly"))]
fn late(gap: i64, refresh: i64) -> bool {
    refresh > 0 && gap > refresh + refresh / 2 && gap < refresh * 8
}

/// Writes the log to `FILE` in `dir`, oldest entry first.
pub fn save(dir: &Path) -> std::io::Result<PathBuf> {
    #[cfg(feature = "nightly")]
    return kept::save(dir);
    #[cfg(not(feature = "nightly"))]
    {
        let _ = dir;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(any(test, feature = "nightly"))]
mod ring {
    use super::Event;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Entry {
        /// Performance counter ticks.
        pub ticks: i64,
        pub values: [i32; 5],
        pub event: Event,
    }

    impl Entry {
        const EMPTY: Self = Self {
            ticks: 0,
            values: [0; 5],
            event: Event::Window,
        };
    }

    /// The newest `N` entries. Its memory is set aside once, with the
    /// program: adding an entry allocates nothing.
    pub struct Ring<const N: usize> {
        entries: [Entry; N],
        /// Where the next entry goes.
        next: usize,
        len: usize,
    }

    impl<const N: usize> Ring<N> {
        pub const fn new() -> Self {
            Self {
                entries: [Entry::EMPTY; N],
                next: 0,
                len: 0,
            }
        }

        pub fn push(&mut self, entry: Entry) {
            self.entries[self.next] = entry;
            self.next = (self.next + 1) % N;
            self.len = (self.len + 1).min(N);
        }

        /// The entries kept, oldest first.
        pub fn oldest_first(&self) -> impl Iterator<Item = &Entry> {
            let start = (self.next + N - self.len) % N;
            (0..self.len).map(move |at| &self.entries[(start + at) % N])
        }
    }

    /// An event's name in the file, and the names of its numbers. A name
    /// starting with `flags` is a set of SetWindowPos flags, and `size` holds
    /// a width and a height.
    pub fn fields(event: Event) -> (&'static str, &'static [&'static str]) {
        match event {
            Event::Window => ("window", &["flags", "x", "y", "w", "h"]),
            // 1 the flyout, 2 the tooltip, 3 the window list.
            Event::Popup => ("popup", &["which", "flags", "x", "y", "size"]),
            Event::DockPaint => ("dock-paint", &["micros", "w", "h", "on_launcher", "gliding"]),
            Event::LauncherPaint => ("launcher-paint", &["micros", "w", "h", "dock_permille", "permille"]),
            Event::TargetLost => ("target-lost", &["surface"]),
            Event::TargetMade => ("target-made", &["surface", "w", "h"]),
            Event::FrameHeld => ("frame-held", &["dock_permille"]),
            Event::RowSkipped => ("row-skipped", &[]),
            Event::LateFrame => ("late-frame", &["micros", "period_micros"]),
            Event::ClockBack => ("clock-back", &["micros"]),
            Event::Glide => ("glide", &["from_px", "to_px", "already_gliding"]),
            Event::GlideEnd => ("glide-end", &["w", "h"]),
            Event::Slide => ("slide", &["from_permille", "to_permille", "animated"]),
            Event::SlideEnd => ("slide-end", &["at_permille", "revealed"]),
            Event::Morph => ("morph", &["opening", "from_w", "from_h", "to_w", "to_h"]),
            Event::MorphEnd => ("morph-end", &["opening"]),
            Event::Suspend => ("suspend", &[]),
            Event::Resume => ("resume", &[]),
            Event::Backdrop => (
                "backdrop",
                &["window", "persistent", "translucent", "accent", "material"],
            ),
            Event::Blur => ("blur", &["window", "micros"]),
            Event::GlassPause => ("glass-pause", &["fading"]),
            Event::GlassResume => ("glass-resume", &[]),
            Event::Foreground => ("foreground", &["window"]),
            Event::PopupAlpha => ("popup-alpha", &["window", "alpha", "made_layered"]),
            Event::PopupPlain => ("popup-plain", &["window"]),
            Event::Place => ("place", &["x", "y", "w", "h", "resized"]),
        }
    }

    /// The parts of a SetWindowPos call that matter here, as words.
    fn position_flags(flags: i32) -> String {
        const NOSIZE: i32 = 0x1;
        const NOMOVE: i32 = 0x2;
        const NOZORDER: i32 = 0x4;
        const SHOW: i32 = 0x40;
        const HIDE: i32 = 0x80;
        let words = [
            (flags & SHOW != 0, "show"),
            (flags & HIDE != 0, "hide"),
            (flags & NOMOVE == 0, "move"),
            (flags & NOSIZE == 0, "size"),
            (flags & NOZORDER == 0, "restack"),
        ];
        let said: Vec<&str> = words.iter().filter(|(on, _)| *on).map(|(_, word)| *word).collect();
        format!("{flags:#06x}({})", said.join(","))
    }

    /// One line of the file: milliseconds since `first`, then the event.
    pub fn line(entry: &Entry, first: i64, frequency: i64) -> String {
        let (name, names) = fields(entry.event);
        let ms = (entry.ticks - first) as f64 * 1000.0 / frequency.max(1) as f64;
        let mut line = format!("{ms:>12.3} {name}");
        for (name, &value) in names.iter().zip(&entry.values) {
            let shown = if name.starts_with("flags") {
                position_flags(value)
            } else if *name == "size" {
                format!("{}x{}", value >> 16, value & 0xffff)
            } else {
                value.to_string()
            };
            line.push_str(&format!(" {name}={shown}"));
        }
        line
    }

    /// The whole file.
    pub fn render<'a>(entries: impl Iterator<Item = &'a Entry>, frequency: i64, heading: &[String]) -> String {
        let entries: Vec<&Entry> = entries.collect();
        let first = entries.first().map_or(0, |entry| entry.ticks);
        let last = entries.last().map_or(0, |entry| entry.ticks);
        let mut text = String::with_capacity(64 * entries.len() + 512);
        for line in heading {
            text.push_str(line);
            text.push('\n');
        }
        text.push_str(&format!(
            "{} entries over {:.1} s, oldest first. Times are ms from the first.\n\n",
            entries.len(),
            (last - first) as f64 / frequency.max(1) as f64
        ));
        for entry in entries {
            text.push_str(&line(entry, first, frequency));
            text.push('\n');
        }
        text
    }
}

#[cfg(feature = "nightly")]
mod kept {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

    use super::ring::{Entry, Ring, render};
    use super::{Event, FILE};

    /// A few minutes of an ordinary session, and about half a minute of
    /// unbroken animation at 144 Hz. 1 MB, in Nightly only.
    const KEPT: usize = 32768;

    static LOG: Mutex<Ring<KEPT>> = Mutex::new(Ring::new());

    pub fn ticks() -> i64 {
        let mut ticks = 0;
        unsafe {
            let _ = QueryPerformanceCounter(&mut ticks);
        }
        ticks
    }

    fn frequency() -> i64 {
        let mut frequency = 0;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut frequency);
        }
        frequency.max(1)
    }

    pub fn micros(ticks: i64) -> i32 {
        (ticks.saturating_mul(1_000_000) / frequency()).clamp(0, i32::MAX as i64) as i32
    }

    pub fn push(event: Event, values: [i32; 5]) {
        let entry = Entry {
            ticks: ticks(),
            values,
            event,
        };
        // A poisoned log is still a log.
        LOG.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(entry);
    }

    /// When the last frame came, and one refresh, both in ticks.
    static LAST_FRAME: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static REFRESH: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    pub fn frame() {
        use std::sync::atomic::Ordering::Relaxed;
        let now = ticks();
        let gap = now - LAST_FRAME.swap(now, Relaxed);
        // The refresh rate changes rarely: ask about once a second.
        if FRAMES.fetch_add(1, Relaxed).is_multiple_of(128) {
            REFRESH.store(crate::frame::refresh_ticks().unwrap_or(0), Relaxed);
        }
        let refresh = REFRESH.load(Relaxed);
        if super::late(gap, refresh) {
            push(Event::LateFrame, [micros(gap), micros(refresh), 0, 0, 0]);
        }
    }

    pub fn save(dir: &Path) -> std::io::Result<PathBuf> {
        let entries: Vec<Entry> = {
            let log = LOG.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            log.oldest_first().copied().collect()
        };
        let time = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let heading = [
            format!("{} {} flicker log", crate::channel::NAME, env!("CARGO_PKG_VERSION")),
            format!(
                "Saved {:04}-{:02}-{:02} {:02}:{:02}:{:02}, local time.",
                time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
            ),
            "Numbers only: no titles, names, text or paths.".to_owned(),
        ];
        let path = dir.join(FILE);
        std::fs::write(&path, render(entries.iter(), frequency(), &heading))?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::ring::{Entry, Ring, fields, line, render};
    use super::*;

    fn entry(ticks: i64, event: Event, values: [i32; 5]) -> Entry {
        Entry { ticks, values, event }
    }

    #[test]
    fn a_full_ring_keeps_the_newest_entries_in_order() {
        let mut ring = Ring::<4>::new();
        assert_eq!(ring.oldest_first().count(), 0);
        for at in 0..3 {
            ring.push(entry(at, Event::DockPaint, [at as i32; 5]));
        }
        let kept: Vec<i64> = ring.oldest_first().map(|entry| entry.ticks).collect();
        assert_eq!(kept, [0, 1, 2]);
        for at in 3..11 {
            ring.push(entry(at, Event::DockPaint, [at as i32; 5]));
        }
        let kept: Vec<i64> = ring.oldest_first().map(|entry| entry.ticks).collect();
        assert_eq!(kept, [7, 8, 9, 10]);
    }

    #[test]
    fn a_line_names_the_event_and_each_of_its_numbers() {
        // 1000 ticks a second: tick 2500 is 1.5 s after tick 1000.
        let text = line(&entry(2500, Event::Place, [520, 1135, 880, 56, 1]), 1000, 1000);
        assert_eq!(text, "    1500.000 place x=520 y=1135 w=880 h=56 resized=1");
        // Numbers an event has no name for are left out.
        let text = line(&entry(1000, Event::TargetLost, [1, 7, 7, 7, 7]), 1000, 1000);
        assert_eq!(text, "       0.000 target-lost surface=1");
    }

    #[test]
    fn window_flags_and_popup_sizes_read_as_words() {
        // SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW
        let text = line(&entry(0, Event::Window, [0x57, 1, 2, 3, 4]), 0, 1000);
        assert_eq!(text, "       0.000 window flags=0x0057(show) x=1 y=2 w=3 h=4");
        // A move and resize that also restacks, then hides.
        let text = line(&entry(0, Event::Window, [0x90, 1, 2, 3, 4]), 0, 1000);
        assert!(text.contains("flags=0x0090(hide,move,size,restack)"), "{text}");
        let text = line(&entry(0, Event::Popup, [2, 0x43, 791, 1055, (132 << 16) | 74]), 0, 1000);
        assert_eq!(
            text,
            "       0.000 popup which=2 flags=0x0043(show,restack) x=791 y=1055 size=132x74"
        );
    }

    #[test]
    fn the_file_lists_entries_oldest_first_under_its_heading() {
        let mut ring = Ring::<8>::new();
        ring.push(entry(1000, Event::Suspend, [0; 5]));
        ring.push(entry(3000, Event::Resume, [0; 5]));
        let text = render(ring.oldest_first(), 1000, &["Heading".to_owned()]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Heading");
        assert_eq!(
            lines[1],
            "2 entries over 2.0 s, oldest first. Times are ms from the first."
        );
        assert_eq!(lines[3], "       0.000 suspend");
        assert_eq!(lines[4], "    2000.000 resume");
    }

    #[test]
    fn every_event_has_a_name_of_its_own_and_at_most_five_numbers() {
        let mut names = std::collections::HashSet::new();
        // Each discriminant up to the last event.
        for raw in 0..=Event::Place as u8 {
            let event = unsafe { std::mem::transmute::<u8, Event>(raw) };
            let (name, numbers) = fields(event);
            assert!(names.insert(name), "{name} is used twice");
            assert!(numbers.len() <= 5, "{name}");
        }
    }

    #[test]
    fn a_frame_is_late_after_a_missed_refresh_but_not_after_a_pause() {
        let refresh = 6944;
        assert!(!late(refresh, refresh));
        assert!(!late(refresh + 2000, refresh));
        assert!(late(2 * refresh, refresh));
        assert!(late(5 * refresh, refresh));
        // The animation before ended: this frame starts another.
        assert!(!late(40 * refresh, refresh));
        // No refresh rate known.
        assert!(!late(2 * refresh, 0));
    }

    #[test]
    fn only_a_nightly_build_saves_a_log() {
        let dir = std::env::temp_dir().join(format!("wisp-flicker-log-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        note(Event::Suspend, [0; 5]);
        let saved = save(&dir);
        if ON {
            let text = std::fs::read_to_string(saved.unwrap()).unwrap();
            assert!(text.contains(" suspend"), "{text}");
            assert!(text.contains("Numbers only"), "{text}");
        } else {
            assert!(saved.is_err());
            assert!(!dir.join(FILE).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

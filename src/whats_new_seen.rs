//! Release selection and the local marker for the startup tour.
use crate::update::Version;
use std::{cell::Cell, io::Write, path::Path};
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{KillTimer, SetTimer},
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MARKER: &str = "whats-new-seen";
pub const TIMER: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Slide {
    Plugins,
    Arrange,
    Smoother,
}

pub struct Release {
    pub version: &'static str,
    pub slides: &'static [Slide],
}

// Major releases with a tour, newest first.
const RELEASES: &[Release] = &[Release {
    version: "1.0.0",
    slides: &[Slide::Plugins, Slide::Arrange, Slide::Smoother],
}];

#[derive(Clone, Copy)]
enum Startup {
    Check,
    Waiting(&'static Release),
    Done,
}

thread_local! {
    static SEEN_THIS_RUN: Cell<bool> = const { Cell::new(false) };
    static STARTUP: Cell<Startup> = const { Cell::new(Startup::Done) };
}

fn eligible<'a>(releases: &'a [Release], current: &str, seen: Option<&str>) -> Option<&'a Release> {
    let current = Version::parse(current)?;
    let seen = seen.and_then(Version::parse);
    releases.iter().find(|release| {
        Version::parse(release.version)
            .is_some_and(|version| version <= current && seen.as_ref().is_none_or(|s| *s < version))
    })
}

pub fn manual_release() -> &'static Release {
    eligible(RELEASES, CURRENT, None).unwrap_or(&RELEASES[0])
}

pub fn opened(release: &Release) {
    if eligible(std::slice::from_ref(release), CURRENT, None).is_some() {
        record_current();
    }
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn save(path: &Path, current: &str) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(current.as_bytes())?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn record_current() {
    if SEEN_THIS_RUN.with(|seen| seen.replace(true)) {
        return;
    }
    let path = crate::util::data_dir().join(MARKER);
    if read(&path).as_deref().and_then(Version::parse) >= Version::parse(CURRENT) {
        return;
    }
    if let Err(error) = save(&path, CURRENT) {
        eprintln!("What's new: {error}");
    }
}

pub fn startup(hwnd: HWND, first_run: bool) {
    if first_run {
        record_current();
    } else if eligible(RELEASES, CURRENT, None).is_some() {
        STARTUP.with(|startup| startup.set(Startup::Check));
        unsafe { SetTimer(Some(hwnd), TIMER, 750, None) };
    }
}

pub fn tick(hwnd: HWND) {
    use crate::native_settings;
    let release = if SEEN_THIS_RUN.with(Cell::get) {
        None
    } else {
        match STARTUP.with(Cell::get) {
            Startup::Check => {
                let seen = read(&crate::util::data_path().join(MARKER));
                eligible(RELEASES, CURRENT, seen.as_deref())
            }
            Startup::Waiting(release) => Some(release),
            Startup::Done => None,
        }
    };
    if let Some(release) = release {
        STARTUP.with(|startup| startup.set(Startup::Waiting(release)));
        if native_settings::is_open() || crate::dock::fullscreen::blocks_startup_window() {
            return;
        }
        match native_settings::open_startup_tour(release) {
            Ok(false) => return, // The foreground entered fullscreen while preparing the window.
            // Counts as seen once it is clicked, not for having opened.
            Ok(true) => {}
            Err(error) => eprintln!("What's new: {error}"),
        }
    }
    STARTUP.with(|startup| startup.set(Startup::Done));
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_RELEASES: &[Release] = &[
        Release {
            version: "2.0.0",
            slides: &[],
        },
        Release {
            version: "1.0.0",
            slides: &[],
        },
    ];

    fn tour(current: &str, seen: Option<&str>) -> Option<&'static str> {
        eligible(TWO_RELEASES, current, seen).map(|release| release.version)
    }

    #[test]
    fn major_tours_cover_upgrades_without_repeating_on_patches_or_downgrades() {
        assert_eq!(tour("0.11.2", None), None);
        assert_eq!(tour("1.0.0", None), Some("1.0.0"));
        assert_eq!(tour("1.0.0", Some("0.11.2")), Some("1.0.0"));
        assert_eq!(tour("1.0.1", Some("1.0.0")), None);
        assert_eq!(tour("2.0.0", Some("1.0.0")), Some("2.0.0"));
        assert_eq!(tour("2.0.0", None), Some("2.0.0"));
        assert_eq!(tour("1.0.1", Some("2.0.0")), None);
        assert_eq!(tour("1.0.0-rc.1", None), None);
    }

    #[test]
    fn new_install_marker_suppresses_its_tour_and_damaged_markers_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER);
        save(&path, "1.0.0").unwrap();
        assert_eq!(tour("1.0.0", read(&path).as_deref()), None);
        std::fs::write(&path, "damaged").unwrap();
        assert_eq!(tour("1.0.0", read(&path).as_deref()), Some("1.0.0"));
        save(&path, "2.0.0").unwrap();
        assert_eq!(tour("2.0.0", read(&path).as_deref()), None);
    }
}

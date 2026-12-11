//! Schedules launcher update checks and keeps the notice shared with Settings.
use std::{
    ffi::c_void,
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use windows::Win32::{
    Foundation::{HANDLE, HWND, LPARAM, WPARAM},
    NetworkManagement::IpHelper::*,
    Networking::WinSock::AF_UNSPEC,
    UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer},
};

use crate::update::{self, CheckOutcome, Release};

/// Update-check completion notification; listed in `messages`.
pub const MESSAGE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 9;

pub const CHECK_DONE: usize = 0;
pub const CATCH_UP: usize = 1;
pub const CHECK_NOW: usize = 2;
pub const INSTALLER_REQUEST: isize = 1;
pub const TIMER: usize = 5;
const INTERVAL: Duration = Duration::from_hours(24);
const FIRST_RETRY: Duration = Duration::from_mins(5);

fn retry_delay(failures: u32) -> Duration {
    match failures {
        1 => FIRST_RETRY,
        2 => Duration::from_mins(15),
        3 => Duration::from_hours(1),
        _ => INTERVAL,
    }
}

pub struct Checks {
    pub state: State,
    path: PathBuf,
    enabled: bool,
    route_watch: Option<RouteWatch>,
    pending: Option<Receiver<CheckOutcome>>,
    notify_after_check: bool,
    failures: u32,
    last_attempt: Option<Instant>,
}

impl Checks {
    pub fn new(path: PathBuf) -> Self {
        Self {
            state: State::load(&path),
            path,
            enabled: false,
            route_watch: None,
            pending: None,
            notify_after_check: false,
            failures: 0,
            last_attempt: None,
        }
    }

    pub fn configure(&mut self, hwnd: HWND, enabled: bool) {
        let enabled = enabled && !crate::channel::NIGHTLY;
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.route_watch = RouteWatch::register(hwnd);
            if self.pending.is_none() {
                arm(
                    hwnd,
                    self.state
                        .until_due(crate::util::now_secs())
                        .max(Duration::from_mins(2)),
                );
            }
        } else {
            self.route_watch = None;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER);
            }
        }
    }

    pub fn catch_up(&mut self, hwnd: HWND) {
        if !self.enabled || self.pending.is_some() || !self.state.until_due(crate::util::now_secs()).is_zero() {
            return;
        }
        // A default route can flap, and wake often comes with several route changes.
        if let Some(wait) = self
            .last_attempt
            .and_then(|attempt| FIRST_RETRY.checked_sub(attempt.elapsed()))
        {
            arm(hwnd, wait);
        } else {
            self.start(hwnd, false);
        }
    }

    pub fn start(&mut self, hwnd: HWND, manual: bool) {
        if self.pending.is_some() || crate::channel::NIGHTLY || (!manual && !self.enabled) {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER);
        }
        self.last_attempt = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        let window = hwnd.0 as usize;
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(update::run_helper(manual));
                unsafe {
                    let _ = PostMessageW(Some(HWND(window as _)), MESSAGE, WPARAM(CHECK_DONE), LPARAM(0));
                }
            })
            .is_ok()
        {
            self.pending = Some(rx);
        } else {
            self.record(hwnd, CheckOutcome::Failed("updater didn't start"));
            crate::native_settings::post_update_notice();
        }
    }

    pub fn start_from_installer(&mut self, hwnd: HWND) {
        self.start(hwnd, true);
        self.notify_after_check = self.pending.is_some();
    }

    pub fn complete(&mut self, hwnd: HWND) -> bool {
        let Some(outcome) = self.pending.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return false;
        };
        self.pending = None;
        let notify = std::mem::take(&mut self.notify_after_check) && matches!(&outcome, CheckOutcome::Checked(Some(_)));
        self.record(hwnd, outcome);
        if notify && crate::tray::notify_update(hwnd, &self.state.version) {
            self.state.last_notified.clone_from(&self.state.version);
            let _ = self.state.save(&self.path);
        }
        true
    }

    fn record(&mut self, hwnd: HWND, outcome: CheckOutcome) {
        let last_success = self.state.checked_at;
        match outcome {
            CheckOutcome::Checked(release) => {
                self.state.version = release.as_ref().map(|r| r.version().to_owned()).unwrap_or_default();
                self.state.release = release;
                self.state.checked_at = Some(crate::util::now_secs());
                self.state.failure = None;
            }
            CheckOutcome::Failed(reason) => self.state.failure = Some(reason.into()),
            CheckOutcome::Disabled => {
                if self.enabled {
                    arm(hwnd, INTERVAL);
                }
                return;
            }
        }
        if self.state.save(&self.path).is_err() {
            self.state.checked_at = last_success;
            self.state.failure = Some("update status couldn't be saved".into());
        }
        self.failures = if self.state.failure.is_some() {
            self.failures.saturating_add(1)
        } else {
            0
        };
        if self.enabled {
            arm(hwnd, retry_delay(self.failures));
        }
    }

    pub fn notify(&mut self, hwnd: HWND) {
        if self.enabled && self.state.notify(|version| crate::tray::notify_update(hwnd, version)) {
            let _ = self.state.save(&self.path);
        }
    }
}

fn arm(hwnd: HWND, delay: Duration) {
    unsafe {
        SetTimer(Some(hwnd), TIMER, delay.as_millis() as u32, None);
    }
}

struct RouteWatch(HANDLE);

impl RouteWatch {
    fn register(hwnd: HWND) -> Option<Self> {
        let mut handle = HANDLE::default();
        let result = unsafe { NotifyRouteChange2(AF_UNSPEC, Some(route_changed), hwnd.0, false, &mut handle) };
        result.is_ok().then(|| Self(handle))
    }
}

impl Drop for RouteWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = CancelMibChangeNotify2(self.0);
        }
    }
}

unsafe extern "system" fn route_changed(
    window: *const c_void,
    row: *const MIB_IPFORWARD_ROW2,
    kind: MIB_NOTIFICATION_TYPE,
) {
    unsafe {
        if (kind == MibAddInstance || kind == MibParameterNotification)
            && row.as_ref().is_some_and(|row| row.DestinationPrefix.PrefixLength == 0)
        {
            let _ = PostMessageW(Some(HWND(window.cast_mut())), MESSAGE, WPARAM(CATCH_UP), LPARAM(0));
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    pub version: String,
    last_notified: String,
    pub checked_at: Option<u64>,
    pub failure: Option<String>,
    // Only use download URLs received from a check in this session.
    #[serde(skip)]
    pub release: Option<Release>,
}

impl State {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        file.write_all(toml::to_string(self).map_err(std::io::Error::other)?.as_bytes())?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn available(&self) -> bool {
        crate::update::is_newer(&self.version, env!("CARGO_PKG_VERSION"))
    }

    pub fn notify(&mut self, show: impl FnOnce(&str) -> bool) -> bool {
        if self.available() && self.last_notified != self.version && show(&self.version) {
            self.last_notified.clone_from(&self.version);
            return true;
        }
        false
    }

    pub fn until_due(&self, now: u64) -> Duration {
        self.checked_at
            .and_then(|checked| now.checked_sub(checked))
            .map_or(Duration::ZERO, |age| INTERVAL.saturating_sub(Duration::from_secs(age)))
    }

    pub fn status(&self, now: u64) -> Option<String> {
        if let Some(reason) = &self.failure {
            return Some(format!("Couldn't check: {reason}"));
        }
        let age = now.saturating_sub(self.checked_at?);
        let (count, unit) = match age {
            0..60 => return Some("Checked just now".into()),
            60..3600 => (age / 60, "minute"),
            3600..86400 => (age / 3600, "hour"),
            _ => (age / 86400, "day"),
        };
        let plural = if count == 1 { "" } else { "s" };
        Some(format!("Checked {count} {unit}{plural} ago"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notice_survives_restarts_and_ignores_old_or_invalid_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.toml");
        assert!(!State::load(&path).available());
        let mut state = State {
            version: format!(
                "{}.0.0",
                env!("CARGO_PKG_VERSION")
                    .split('.')
                    .next()
                    .unwrap()
                    .parse::<u32>()
                    .unwrap()
                    + 1
            ),
            ..Default::default()
        };
        assert!(state.available());
        assert!(!state.notify(|_| false));
        assert!(state.last_notified.is_empty());
        assert!(state.notify(|_| true));
        assert!(!state.notify(|_| panic!("already notified")));
        state.checked_at = Some(100_000);
        state.save(&path).unwrap();
        let loaded = State::load(&path);
        assert_eq!(loaded.last_notified, loaded.version);
        assert_eq!(loaded.checked_at, state.checked_at);
        assert_eq!(loaded.status(103_600).as_deref(), Some("Checked 1 hour ago"));
        assert!(loaded.available());
        for version in ["0.1.0", env!("CARGO_PKG_VERSION"), "oops", "0.99", "0.9.0-beta"] {
            state.version = version.into();
            assert!(!state.available(), "{version}");
        }
        std::fs::write(path.clone(), "broken").unwrap();
        assert!(!State::load(&path).available());
    }

    #[test]
    fn retries_then_returns_to_daily_checks() {
        assert_eq!(
            (1..=5).map(|n| retry_delay(n).as_secs()).collect::<Vec<_>>(),
            [300, 900, 3600, 86400, 86400]
        );
    }

    #[test]
    fn resume_is_due_without_a_recent_success() {
        let mut state = State::default();
        let now = 100_000;
        assert!(state.until_due(now).is_zero());
        state.checked_at = Some(now - INTERVAL.as_secs() + 1);
        state.failure = Some("network or GitHub unavailable".into());
        assert_eq!(state.until_due(now), Duration::from_secs(1));
        assert!(state.until_due(now + 1).is_zero());
        state.checked_at = Some(now + 1);
        assert!(state.until_due(now).is_zero());
    }
}

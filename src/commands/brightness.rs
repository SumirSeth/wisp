//! Display brightness, for the Now page's slider.
//!
//! A laptop's own panel is set the way Windows' own slider sets it, through
//! the display driver's backlight requests on `\\.\LCD`. A desktop monitor is
//! set over DDC/CI, its luminance control (VCP code 0x10), with Windows'
//! high-level brightness calls as the fallback. DDC/CI is on nearly every
//! monitor of the last fifteen years, unless the monitor's own menu turns it
//! off or a dock, KVM switch or adapter does not pass it on.
//!
//! DDC/CI is slow (tens to hundreds of milliseconds a transfer) and some
//! monitors misbehave when asked too often. So all of it runs on one thread
//! of its own: it reads when first requested and again when the state is read, at
//! most every [`READ_EVERY`], and writes only the newest value of a drag, no
//! faster than one transfer per [`WRITE_GAP`]. The slider sets every display
//! that answers to the same level and shows the first one: the laptop panel,
//! else the primary monitor.

use std::{
    sync::{
        Mutex, OnceLock,
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Devices::Display::{
            DISPLAY_BRIGHTNESS, DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
            GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS, PHYSICAL_MONITOR, SetMonitorBrightness, SetVCPFeature,
        },
        Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, LPARAM, POINT, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint},
        Storage::FileSystem::{
            CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            IO::DeviceIoControl,
            Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        },
    },
    core::{BOOL, w},
};

/// How often a reading is repeated at most. A monitor's own buttons send no event.
const READ_EVERY: Duration = Duration::from_secs(10);
/// The shortest time between two writes to a monitor. DDC/CI asks a host to
/// wait 50 ms after a write; some monitors need more.
const WRITE_GAP: Duration = Duration::from_millis(150);
/// A monitor that has not been spoken to for a while can miss a transfer, so
/// the first reading is tried this often before it counts as unanswered.
const TRIES: u32 = 3;
const RETRY_AFTER: Duration = Duration::from_millis(250);
/// The luminance control of the DDC/CI command set.
const VCP_LUMINANCE: u8 = 0x10;

enum Msg {
    Read,
    Set(u32, Sender<Result<(), String>>),
}

struct Worker {
    tx: Mutex<Sender<Msg>>,
    /// The level shown, 0 to 100: `None` before the first reading, `Some(None)`
    /// when no display answers.
    shown: Mutex<Option<Option<u32>>>,
}

static WORKER: OnceLock<Worker> = OnceLock::new();

/// Starts the brightness thread and its first reading. `changed` is called
/// from that thread when a reading differs from what was shown.
pub fn start(changed: impl Fn() + Send + 'static) {
    let (tx, rx) = channel();
    if WORKER
        .set(Worker {
            tx: Mutex::new(tx),
            shown: Mutex::new(None),
        })
        .is_err()
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("brightness".into())
        .spawn(move || work(rx, changed));
    if spawned.is_err() {
        set_shown(Some(None));
    }
}

/// The level to show, 0 to 100, without waiting for the displays. Asks for a
/// new reading when the last one is old.
pub fn state() -> Option<Option<u32>> {
    let worker = WORKER.get()?;
    if let Ok(tx) = worker.tx.lock() {
        let _ = tx.send(Msg::Read);
    }
    worker.shown.lock().ok().and_then(|s| *s)
}

/// Sets every display that answers to `percent`. The commands worker waits
/// for the hardware result while the launcher stays responsive.
pub fn set(percent: u32) -> Result<(), String> {
    let worker = WORKER.get().ok_or("Brightness is not available.")?;
    let (reply, result) = channel();
    worker
        .tx
        .lock()
        .map_err(|_| "Brightness is not available.")?
        .send(Msg::Set(percent.min(100), reply))
        .map_err(|_| "Brightness is not available.")?;
    result.recv().map_err(|_| "Brightness is not available.")?
}

fn set_shown(level: Option<Option<u32>>) -> bool {
    let Some(worker) = WORKER.get() else { return false };
    let Ok(mut shown) = worker.shown.lock() else {
        return false;
    };
    let changed = *shown != level;
    *shown = level;
    changed
}

pub fn note(percent: u32) {
    set_shown(Some(Some(percent)));
}

/// The cached level, without asking the displays.
pub fn shown() -> Option<Option<u32>> {
    WORKER.get()?.shown.lock().ok().and_then(|s| *s)
}

fn work(rx: Receiver<Msg>, changed: impl Fn()) {
    let mut displays = Vec::new();
    let read = |displays: &mut Vec<Display>, first: bool| {
        // (the old handles are released before the displays are opened again)
        displays.clear();
        *displays = Display::all(first);
        let level = displays.first().map(|d| percent_of(d.range, d.value));
        if set_shown(Some(level)) {
            changed();
        }
    };
    read(&mut displays, true);
    let mut read_at = Instant::now();
    let mut written_at: Option<Instant> = None;
    while let Ok(msg) = rx.recv() {
        match msg {
            Msg::Set(percent, reply) => {
                if let Some(wait) = written_at.and_then(|t| WRITE_GAP.checked_sub(t.elapsed())) {
                    std::thread::sleep(wait);
                }
                let result = match displays.is_empty() {
                    true => Err("Brightness is not available.".to_owned()),
                    false => {
                        let writes = displays
                            .iter_mut()
                            .map(|display| display.write(value_of(display.range, percent)));
                        write_result(writes)
                    }
                };
                written_at = Some(Instant::now());
                if result.is_err() {
                    // Handles can go stale after a display or power change.
                    // Reopen and publish the actual level before acknowledging.
                    read(&mut displays, false);
                } else {
                    set_shown(Some(displays.first().map(|d| percent_of(d.range, d.value))));
                }
                read_at = Instant::now();
                let _ = reply.send(result);
            }
            Msg::Read if read_at.elapsed() >= READ_EVERY => {
                read(&mut displays, false);
                read_at = Instant::now();
            }
            Msg::Read => {}
        }
    }
}

fn write_result(writes: impl Iterator<Item = windows::core::Result<()>>) -> Result<(), String> {
    // Attempt every display, even if an earlier one failed.
    let mut first_error = None;
    for result in writes {
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), |error| {
        Err(format!("Could not set display brightness: {error}"))
    })
}

/// A level as a percent of the display's range.
fn percent_of((min, max): (u32, u32), value: u32) -> u32 {
    if max <= min {
        return 0;
    }
    ((value.clamp(min, max) - min) as f32 * 100.0 / (max - min) as f32).round() as u32
}

/// The display's own level for a percent, rounded to a whole step.
fn value_of((min, max): (u32, u32), percent: u32) -> u32 {
    if max <= min {
        return min;
    }
    min + (percent.min(100) as f32 / 100.0 * (max - min) as f32).round() as u32
}

/// A display that answered, with its range and level.
struct Display {
    way: Way,
    range: (u32, u32),
    value: u32,
}

enum Way {
    /// A laptop's own panel; its level is a percent.
    Lcd(HANDLE),
    /// A monitor, by its luminance control (`true`) or Windows' high-level call.
    Ddc(Vec<PHYSICAL_MONITOR>, usize, bool),
}

impl Display {
    /// Every display that answers: the laptop panel first, then the monitors,
    /// the primary one first.
    fn all(first: bool) -> Vec<Display> {
        let mut out: Vec<Display> = Display::lcd().into_iter().collect();
        for monitor in monitors() {
            let tries = if first { TRIES } else { 1 };
            for attempt in 0..tries {
                if attempt > 0 {
                    std::thread::sleep(RETRY_AFTER);
                }
                if let Some(display) = Display::ddc(monitor) {
                    out.push(display);
                    break;
                }
            }
        }
        out
    }

    fn lcd() -> Option<Display> {
        unsafe {
            let handle = CreateFileW(
                w!(r"\\.\LCD"),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
            .ok()?;
            let (mut levels, mut got) = (DISPLAY_BRIGHTNESS::default(), 0u32);
            let read = DeviceIoControl(
                handle,
                IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
                None,
                0,
                Some((&mut levels as *mut DISPLAY_BRIGHTNESS).cast()),
                size_of::<DISPLAY_BRIGHTNESS>() as u32,
                Some(&mut got),
                None,
            );
            if read.is_err() {
                let _ = CloseHandle(handle);
                return None;
            }
            // The panel keeps a level for mains and one for the battery.
            let mut power = SYSTEM_POWER_STATUS::default();
            let mains = GetSystemPowerStatus(&mut power).is_ok() && power.ACLineStatus == 1;
            let level = if mains {
                levels.ucACBrightness
            } else {
                levels.ucDCBrightness
            };
            Some(Display {
                way: Way::Lcd(handle),
                range: (0, 100),
                value: u32::from(level.min(100)),
            })
        }
    }

    fn ddc(monitor: HMONITOR) -> Option<Display> {
        unsafe {
            let mut n = 0u32;
            GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut n).ok()?;
            if n == 0 {
                return None;
            }
            let mut all = vec![PHYSICAL_MONITOR::default(); n as usize];
            GetPhysicalMonitorsFromHMONITOR(monitor, &mut all).ok()?;
            // The luminance control first: Windows' high-level calls read the
            // whole capabilities string, which some monitors do not survive often.
            let mut found = None;
            for (i, m) in all.iter().enumerate() {
                let (mut current, mut max) = (0u32, 0u32);
                if GetVCPFeatureAndVCPFeatureReply(
                    m.hPhysicalMonitor,
                    VCP_LUMINANCE,
                    None,
                    &mut current,
                    Some(&mut max),
                ) != 0
                    && max > 0
                {
                    found = Some((i, true, (0, max), current.min(max)));
                    break;
                }
            }
            if found.is_none() {
                for (i, m) in all.iter().enumerate() {
                    let (mut min, mut current, mut max) = (0u32, 0u32, 0u32);
                    if GetMonitorBrightness(m.hPhysicalMonitor, &mut min, &mut current, &mut max) != 0 && max > min {
                        found = Some((i, false, (min, max), current));
                        break;
                    }
                }
            }
            let Some((index, direct, range, value)) = found else {
                let _ = DestroyPhysicalMonitors(&all);
                return None;
            };
            Some(Display {
                way: Way::Ddc(all, index, direct),
                range,
                value,
            })
        }
    }

    fn write(&mut self, value: u32) -> windows::core::Result<()> {
        let value = value.clamp(self.range.0, self.range.1);
        unsafe {
            match &self.way {
                Way::Lcd(handle) => {
                    // Both levels, for mains and battery, as Windows' own slider sets them.
                    let level = value.min(100) as u8;
                    let levels = DISPLAY_BRIGHTNESS {
                        ucDisplayPolicy: 3,
                        ucACBrightness: level,
                        ucDCBrightness: level,
                    };
                    let mut got = 0u32;
                    DeviceIoControl(
                        *handle,
                        IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
                        Some((&levels as *const DISPLAY_BRIGHTNESS).cast()),
                        size_of::<DISPLAY_BRIGHTNESS>() as u32,
                        None,
                        0,
                        Some(&mut got),
                        None,
                    )?;
                }
                Way::Ddc(all, index, direct) => {
                    let handle = all[*index].hPhysicalMonitor;
                    let written = if *direct {
                        SetVCPFeature(handle, VCP_LUMINANCE, value)
                    } else {
                        SetMonitorBrightness(handle, value)
                    };
                    BOOL(written).ok()?;
                }
            }
        }
        self.value = value;
        Ok(())
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        unsafe {
            match &self.way {
                Way::Lcd(handle) => {
                    let _ = CloseHandle(*handle);
                }
                Way::Ddc(all, _, _) => {
                    let _ = DestroyPhysicalMonitors(all);
                }
            }
        }
    }
}

unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
    // SAFETY: `list` is the vector `monitors` passes for the time of the call.
    unsafe { (*(list.0 as *mut Vec<HMONITOR>)).push(monitor) };
    BOOL(1)
}

/// The monitors Windows lists, the primary one first.
fn monitors() -> Vec<HMONITOR> {
    let mut all: Vec<HMONITOR> = Vec::new();
    let primary = unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut all as *mut Vec<HMONITOR> as isize),
        );
        MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
    };
    all.sort_by_key(|m| *m != primary);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_failure_is_surfaced_and_remaining_displays_are_attempted() {
        let mut attempted = 0;
        let writes = [
            Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)),
            Ok(()),
        ]
        .into_iter()
        .inspect(|_| attempted += 1);
        assert!(write_result(writes).is_err());
        assert_eq!(attempted, 2);
        assert!(write_result([Ok(())].into_iter()).is_ok());
    }

    #[test]
    fn percents_and_display_levels_map_both_ways() {
        for range in [(0, 100), (10, 90), (0, 255), (5, 6)] {
            assert_eq!(percent_of(range, range.0), 0);
            assert_eq!(percent_of(range, range.1), 100);
            for percent in 0..=100 {
                let value = value_of(range, percent);
                assert!((range.0..=range.1).contains(&value));
            }
        }
        assert_eq!(value_of((0, 100), 37), 37);
        assert_eq!(percent_of((0, 100), 37), 37);
        assert_eq!(value_of((20, 80), 50), 50);
        assert_eq!(percent_of((0, 100), 250), 100, "a level past the top is the top");
        assert_eq!(percent_of((50, 50), 50), 0, "an empty range does not divide by zero");
        assert_eq!(value_of((50, 50), 70), 50);
    }
}

#[cfg(test)]
mod this_pc {
    /// On the PC it runs on, by hand: which displays answer and at what level. Reads only.
    #[test]
    #[ignore = "asks the displays of the PC it runs on for their brightness; run by hand"]
    fn what_this_pcs_displays_say() {
        let started = std::time::Instant::now();
        let displays = super::Display::all(true);
        println!(
            "monitors {} answering {} levels {:?} in {:?}",
            super::monitors().len(),
            displays.len(),
            displays.iter().map(|d| (d.range, d.value)).collect::<Vec<_>>(),
            started.elapsed()
        );
    }
}

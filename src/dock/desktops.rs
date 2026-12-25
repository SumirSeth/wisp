//! Windows' virtual desktops: which exist, which one shows, and switching.
//!
//! Explorer keeps the desktop list in the registry. Switching goes through
//! Windows' own shortcut, Ctrl+Win+Left or Right, because the COM interface
//! for it is undocumented and changes between Windows builds.

use std::thread::JoinHandle;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LCONTROL, VK_LEFT, VK_LWIN, VK_RIGHT};
use windows::core::{HSTRING, PCWSTR, w};

const KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Desktops {
    /// The desktop that shows, from 0.
    pub current: usize,
    /// Each desktop's name, or "Desktop n" if the user never named it.
    pub names: Vec<String>,
}

/// Watches the registry key Explorer updates when the shown desktop changes.
pub struct Watch {
    stop: HANDLE,
    worker: Option<JoinHandle<()>>,
}

impl Watch {
    pub fn new(hwnd: HWND, msg: u32) -> Option<Self> {
        let stop = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let mut watch = Self { stop, worker: None };
        let (stop, target) = (stop.0 as isize, hwnd.0 as isize);
        watch.worker = Some(
            std::thread::Builder::new()
                .spawn(move || {
                    watch_desktop(HANDLE(stop as *mut _), HWND(target as *mut _), msg);
                })
                .ok()?,
        );
        Some(watch)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.stop);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        unsafe {
            let _ = CloseHandle(self.stop);
        }
    }
}

fn watch_desktop(stop: HANDLE, target: HWND, msg: u32) {
    use windows::Win32::System::Registry::{
        HKEY, KEY_NOTIFY, KEY_READ, REG_NOTIFY_CHANGE_LAST_SET, RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW,
    };
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, KEY, None, KEY_NOTIFY | KEY_READ, &mut key).is_err() {
            return;
        }
        let Ok(event) = CreateEventW(None, false, false, None) else {
            let _ = RegCloseKey(key);
            return;
        };
        let mut shown = reg_binary(KEY, w!("CurrentVirtualDesktop"));
        loop {
            if RegNotifyChangeKeyValue(key, false, REG_NOTIFY_CHANGE_LAST_SET, Some(event), true).is_err()
                || WaitForMultipleObjects(&[stop, event], false, INFINITE).0 != WAIT_OBJECT_0.0 + 1
            {
                break;
            }
            let now = reg_binary(KEY, w!("CurrentVirtualDesktop"));
            if now != shown {
                shown = now;
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(target), msg, WPARAM(0), LPARAM(0));
            }
        }
        let _ = RegCloseKey(key);
        let _ = CloseHandle(event);
    }
}

/// Reads the desktops. With one desktop, Explorer may not have written the list yet.
pub fn read() -> Desktops {
    let ids = reg_binary(KEY, w!("VirtualDesktopIDs"));
    let current = reg_binary(KEY, w!("CurrentVirtualDesktop"));
    let (current, count) = position(&ids, &current);
    let names = (0..count)
        .map(|i| {
            ids.as_chunks::<16>()
                .0
                .get(i)
                .and_then(|id| {
                    let sub = HSTRING::from(format!(
                        r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops\Desktops\{}",
                        guid(id)
                    ));
                    reg_string(PCWSTR(sub.as_ptr()), w!("Name"))
                })
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| format!("Desktop {}", i + 1))
        })
        .collect();
    Desktops { current, names }
}

/// The current desktop's index and the number of desktops, from Explorer's
/// list of 16-byte desktop IDs.
fn position(ids: &[u8], current: &[u8]) -> (usize, usize) {
    let count = (ids.len() / 16).max(1);
    let index = ids
        .as_chunks::<16>()
        .0
        .iter()
        .position(|id| id[..] == *current)
        .unwrap_or(0);
    (index, count)
}

/// A desktop ID as its registry key name, such as `{2EDA9EEE-5A3A-4CC0-...}`.
fn guid(id: &[u8]) -> String {
    let u32le = u32::from_le_bytes([id[0], id[1], id[2], id[3]]);
    let u16le = |i: usize| u16::from_le_bytes([id[i], id[i + 1]]);
    let hex = |range: std::ops::Range<usize>| id[range].iter().map(|b| format!("{b:02X}")).collect::<String>();
    format!(
        "{{{u32le:08X}-{:04X}-{:04X}-{}-{}}}",
        u16le(4),
        u16le(6),
        hex(8..10),
        hex(10..16)
    )
}

/// Shows the next desktop to the right, or to the left.
pub fn switch(right: bool) {
    let arrow = if right { VK_RIGHT } else { VK_LEFT };
    if let Err(error) = super::keys::press(&[VK_LCONTROL, VK_LWIN, arrow]) {
        eprintln!("Dock desktops: {error}");
    }
}

fn reg_binary(sub: PCWSTR, value: PCWSTR) -> Vec<u8> {
    let mut size = 0u32;
    unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            sub,
            value,
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut size),
        )
        .is_err()
        {
            return Vec::new();
        }
        let mut data = vec![0u8; size as usize];
        if RegGetValueW(
            HKEY_CURRENT_USER,
            sub,
            value,
            RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_err()
        {
            return Vec::new();
        }
        data.truncate(size as usize);
        data
    }
}

fn reg_string(sub: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut size = size_of_val(&buffer) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_current_desktop_in_the_list() {
        let a = [1u8; 16];
        let b = [2u8; 16];
        let c = [3u8; 16];
        let ids: Vec<u8> = [a, b, c].concat();
        assert_eq!(position(&ids, &b), (1, 3));
        assert_eq!(position(&ids, &c), (2, 3));
        // An unknown or missing current desktop falls back to the first.
        assert_eq!(position(&ids, &[9u8; 16]), (0, 3));
        // Before the user adds a desktop, Explorer may write no list.
        assert_eq!(position(&[], &[]), (0, 1));
    }

    #[test]
    fn formats_ids_as_registry_key_names() {
        let id = [
            0xEE, 0x9E, 0xDA, 0x2E, 0x3A, 0x5A, 0xC0, 0x4C, 0x8A, 0xBD, 0x84, 0x14, 0xB8, 0x76, 0x5F, 0x35,
        ];
        assert_eq!(guid(&id), "{2EDA9EEE-5A3A-4CC0-8ABD-8414B8765F35}");
    }

    #[test]
    fn reads_this_machine_without_failing() {
        let desktops = read();
        assert!(desktops.current < desktops.names.len());
        assert!(desktops.names.iter().all(|name| !name.is_empty()));
    }
}

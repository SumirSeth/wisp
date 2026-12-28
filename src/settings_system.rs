//! What Settings asks of Windows: Start with Windows, the PowerToys Run
//! check, and opening the config file.

use std::path::{Path, PathBuf};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::Diagnostics::ToolHelp::*,
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::{Owned, PCWSTR, w},
};

fn wide(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.as_ref().encode_wide().chain(Some(0)).collect()
}

pub use crate::system::autostart_enabled;

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    crate::system::set_autostart(enabled).map_err(|error| {
        if enabled {
            format!("Cannot start Wisp with Windows: {error}")
        } else {
            format!("Cannot turn off Start with Windows: {error}")
        }
    })
}

pub fn notify_launcher() {
    post_reload(0);
}

pub(crate) const PLUGIN_PACKAGES_CHANGED: usize = 1;

pub fn notify_plugin_packages_changed() {
    post_reload(PLUGIN_PACKAGES_CHANGED);
}

fn post_reload(reason: usize) {
    unsafe {
        if let Ok(hwnd) = FindWindowW(crate::channel::LAUNCHER_CLASS, None) {
            let _ = PostMessageW(Some(hwnd), crate::messages::WM_APP_RELOAD, WPARAM(reason), LPARAM(0));
        }
    }
}

pub fn powertoys_run_enabled() -> Result<bool, String> {
    let settings =
        std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("Microsoft/PowerToys/settings.json"));
    let setting = match settings.map(std::fs::read_to_string) {
        Some(Ok(text)) => Some(powerlauncher_setting(&text)),
        Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => Some(Err(error.to_string())),
        _ => None,
    };
    // A running launcher also signals a conflict if its settings cannot be read.
    let running = powerlauncher_process_running()?;
    if running {
        return Ok(true);
    }
    setting.unwrap_or(Ok(false))
}

fn powerlauncher_setting(text: &str) -> Result<bool, String> {
    let json: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("Cannot read PowerToys settings: {error}"))?;
    Ok(json
        .get("enabled")
        .and_then(|enabled| enabled.get("PowerToys Run"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false))
}

fn powerlauncher_process_running() -> Result<bool, String> {
    unsafe {
        let snapshot = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(|error| error.to_string())?);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut has_entry = Process32FirstW(*snapshot, &mut entry).is_ok();
        while has_entry {
            let len = entry
                .szExeFile
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case("PowerToys.PowerLauncher.exe") {
                return Ok(true);
            }
            has_entry = Process32NextW(*snapshot, &mut entry).is_ok();
        }
        Ok(false)
    }
}

pub fn has_shortcut_conflict(shortcut: &str, powertoys_enabled: bool) -> bool {
    powertoys_enabled && crate::hotkey::parse(shortcut).ok() == crate::hotkey::parse("Alt+Space").ok()
}

pub fn open_plugins_folder(data: &Path) -> Result<(), String> {
    let path =
        crate::plugins::create_plugins_dir(data).map_err(|error| format!("Cannot open the plugins folder: {error}"))?;
    let path_wide = wide(path);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("explore"),
            PCWSTR(path_wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        return Err("Cannot open the plugins folder.".into());
    }
    Ok(())
}

pub fn open_link(hwnd: HWND, url: &str) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.contains(char::is_control) {
        return Err("Invalid homepage address.".into());
    }
    let url = windows::core::HSTRING::from(url);
    let result = unsafe { ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(url.as_ptr()), None, None, SW_SHOWNORMAL) };
    if result.0 as isize <= 32 {
        return Err("Couldn't open the link.".into());
    }
    Ok(())
}

pub fn open_config(path: &Path) -> Result<(), String> {
    let path_wide = wide(path);
    let result = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(path_wide.as_ptr()), None, None, SW_SHOWNORMAL) };
    if result.0 as isize > 32 {
        return Ok(());
    }
    std::process::Command::new("notepad.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Cannot open config.toml: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_powertoys_run_flag() {
        assert!(powerlauncher_setting(r#"{"enabled":{"PowerToys Run":true}}"#).unwrap());
        for text in [
            r#"{"enabled":{"PowerToys Run":false}}"#,
            r#"{"PowerToys Run":true}"#,
            "{}",
        ] {
            assert!(!powerlauncher_setting(text).unwrap());
        }
        assert!(powerlauncher_setting("{").is_err());
    }

    #[test]
    fn conflict_uses_parsed_keys_and_modifiers() {
        assert!(has_shortcut_conflict("alt + space", true));
        assert!(!has_shortcut_conflict("Ctrl+Space", true));
        assert!(!has_shortcut_conflict("Alt+Shift+Space", true));
        assert!(!has_shortcut_conflict("Alt+Space", false));
        assert!(!has_shortcut_conflict("invalid", true));
    }
}

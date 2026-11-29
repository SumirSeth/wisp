//! Opens apps and URLs and runs commands through the Windows shell.

use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, Result, w};

/// Uses `AppsFolder` to open both desktop and Microsoft Store apps.
pub fn app(id: &str, path: Option<&str>, admin: bool) -> Result<()> {
    if admin && let Some(path) = path {
        return execute(path, None, true);
    }
    unsafe {
        let name = HSTRING::from(format!("shell:AppsFolder\\{id}"));
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&name, None, &mut pidl, 0, None)?;
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI,
            lpIDList: pidl.cast(),
            lpVerb: if admin { w!("runas") } else { PCWSTR::null() },
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let result = ShellExecuteExW(&mut info);
        CoTaskMemFree(Some(pidl.cast()));
        result
    }
}

pub fn open(target: &str) -> Result<()> {
    execute(target, None, false)
}

pub fn shell(command: &str, admin: bool) -> Result<()> {
    execute(&system_tool(r"System32\cmd.exe"), Some(&format!("/k {command}")), admin)
}

pub fn notepad(path: &str) -> Result<()> {
    execute(
        &system_tool(r"System32\notepad.exe"),
        Some(&format!("\"{path}\"")),
        false,
    )
}

/// Shows the file's Properties, as the taskbar's menu does.
pub fn properties(path: &str) -> Result<()> {
    let file = HSTRING::from(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("properties"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
}

pub fn reveal(path: &str) -> Result<()> {
    // A file manager set as the folder handler, such as rustyfiles or Files,
    // opens the folder; only Explorer takes /select.
    if other_file_manager()
        && let Some(folder) = std::path::Path::new(path).parent().and_then(|p| p.to_str())
        && !folder.is_empty()
    {
        return open(folder);
    }
    execute(
        &system_tool("explorer.exe"),
        Some(&format!("/select,\"{path}\"")),
        false,
    )
}

/// Opens Settings in the launcher process through its deferred window message.
pub fn settings(welcome: bool) -> Result<()> {
    unsafe {
        if let Ok(hwnd) = windows::Win32::UI::WindowsAndMessaging::FindWindowW(crate::channel::LAUNCHER_CLASS, None) {
            windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(hwnd),
                crate::channel::NATIVE_SETTINGS_MESSAGE,
                windows::Win32::Foundation::WPARAM(if welcome { 4 } else { 0 }),
                windows::Win32::Foundation::LPARAM(0),
            )?;
        }
    }
    Ok(())
}
pub fn update_settings() -> Result<()> {
    unsafe {
        if let Ok(hwnd) = windows::Win32::UI::WindowsAndMessaging::FindWindowW(crate::channel::LAUNCHER_CLASS, None) {
            windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(hwnd),
                crate::channel::NATIVE_SETTINGS_MESSAGE,
                windows::Win32::Foundation::WPARAM(3),
                windows::Win32::Foundation::LPARAM(0),
            )?;
        }
    }
    Ok(())
}

/// Whether the user made another file manager open folders: a per-user
/// command for the folder's `open` verb, as such apps register themselves.
fn other_file_manager() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let mut buffer = [0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Classes\Folder\shell\open\command"),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    }
    .is_ok();
    let command = String::from_utf16_lossy(&buffer[..(size as usize / 2).min(buffer.len())]);
    found && is_other_file_manager(command.trim_end_matches('\0'))
}

fn is_other_file_manager(command: &str) -> bool {
    !command.trim().is_empty() && !command.to_lowercase().contains("explorer.exe")
}

/// Uses an absolute path to avoid running a same-named executable in the
/// current directory.
fn system_tool(relative: &str) -> String {
    let mut buf = [0u16; 260];
    let len = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    let windows = if len > 0 && len < buf.len() {
        String::from_utf16_lossy(&buf[..len])
    } else {
        r"C:\Windows".into()
    };
    format!(r"{windows}\{relative}")
}

fn execute(file: &str, params: Option<&str>, admin: bool) -> Result<()> {
    let file = HSTRING::from(file);
    let params = params.map(HSTRING::from);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: if admin { w!("runas") } else { w!("open") },
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
}

/// Identifies user cancellation, including a dismissed UAC prompt.
pub fn is_cancelled(error: &windows::core::Error) -> bool {
    error.code() == ERROR_CANCELLED.to_hresult()
}

#[cfg(test)]
mod file_manager_tests {
    #[test]
    fn a_folder_handler_other_than_explorer_counts() {
        assert!(super::is_other_file_manager(
            r#""C:\Users\me\AppData\Local\rustyfiles\current\rustyfiles.exe" "%1""#
        ));
        assert!(!super::is_other_file_manager(r"C:\Windows\Explorer.exe /idlist,%I,%L"));
        assert!(!super::is_other_file_manager("  "));
    }
}

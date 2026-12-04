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
    reveal_with(
        path,
        other_file_manager(),
        |folder| execute_with_verb(folder, None, PCWSTR::null()),
        |path| {
            execute(
                &system_tool("explorer.exe"),
                Some(&format!("/select,\"{path}\"")),
                false,
            )
        },
    )
}

fn reveal_with(
    path: &str,
    custom: bool,
    open_folder: impl FnOnce(&str) -> Result<()>,
    select: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    if custom
        && let Some(folder) = std::path::Path::new(path)
            .parent()
            .and_then(|p| p.to_str())
            .filter(|p| !p.is_empty())
        && open_folder(folder).is_ok()
    {
        return Ok(());
    }
    // A stale registration must not strand Open file location.
    select(path)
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

/// Ask the shell for the effective default verb, including machine-wide
/// registrations and Directory overrides. No explicit "open" verb is forced.
fn other_file_manager() -> bool {
    folder_handler_is_custom(association_command)
}

fn folder_handler_is_custom(mut resolve: impl FnMut(&str) -> Option<String>) -> bool {
    // Directory is the more specific association. Its Explorer command must
    // also override a custom command inherited from Folder.
    ["Directory", "Folder"]
        .into_iter()
        .find_map(&mut resolve)
        .is_some_and(|command| is_other_file_manager(&command))
}

fn association_command(class: &str) -> Option<String> {
    let class = HSTRING::from(class);
    let mut len = 0;
    unsafe {
        let _ = AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_COMMAND, &class, PCWSTR::null(), None, &mut len);
        if len == 0 || len > 32768 {
            return None;
        }
        let mut buffer = vec![0u16; len as usize];
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_COMMAND,
            &class,
            PCWSTR::null(),
            Some(windows::core::PWSTR(buffer.as_mut_ptr())),
            &mut len,
        )
        .ok()
        .ok()?;
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end]))
    }
}

fn is_other_file_manager(command: &str) -> bool {
    let command = command.trim();
    let executable = match command.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next().unwrap_or_default(),
        None => command.split_whitespace().next().unwrap_or_default(),
    };
    let name = executable.rsplit(['\\', '/']).next().unwrap_or_default();
    !name.is_empty() && !name.eq_ignore_ascii_case("explorer.exe") && !name.eq_ignore_ascii_case("explorer")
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
    execute_with_verb(file, params, if admin { w!("runas") } else { w!("open") })
}

fn execute_with_verb(file: &str, params: Option<&str>, verb: PCWSTR) -> Result<()> {
    let file = HSTRING::from(file);
    let params = params.map(HSTRING::from);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: verb,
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
    fn directory_handler_takes_precedence_over_folder_fallback() {
        use super::folder_handler_is_custom;
        assert!(!folder_handler_is_custom(|class| Some(
            if class == "Directory" {
                "explorer.exe %1"
            } else {
                "files.exe %1"
            }
            .into()
        )));
        assert!(folder_handler_is_custom(
            |class| (class == "Directory").then(|| "files.exe %1".into())
        ));
        assert!(folder_handler_is_custom(
            |class| (class == "Folder").then(|| "files.exe %1".into())
        ));
        assert!(!folder_handler_is_custom(|_| None));
    }

    #[test]
    fn failed_custom_handler_falls_back_to_selecting_the_original_file() {
        let path = r"C:\work\report.txt";
        super::reveal_with(
            path,
            true,
            |folder| {
                assert_eq!(folder, r"C:\work");
                Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
            },
            |selected| {
                assert_eq!(selected, path);
                Ok(())
            },
        )
        .unwrap();
        super::reveal_with(path, true, |_| Ok(()), |_| panic!("custom handler succeeded")).unwrap();
        super::reveal_with(
            path,
            false,
            |_| panic!("Explorer handler"),
            |selected| {
                assert_eq!(selected, path);
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn explorer_is_identified_by_executable_instead_of_arguments() {
        assert!(!super::is_other_file_manager(r#""C:\Windows\EXPLORER.EXE" "%1""#));
        assert!(super::is_other_file_manager(r#""C:\apps\myexplorer.exe" "%1""#));
        assert!(super::is_other_file_manager(
            r#""C:\apps\files.exe" "C:\Windows\explorer.exe""#
        ));
    }

    #[test]
    fn a_folder_handler_other_than_explorer_counts() {
        assert!(super::is_other_file_manager(
            r#""C:\Users\me\AppData\Local\rustyfiles\current\rustyfiles.exe" "%1""#
        ));
        assert!(!super::is_other_file_manager(r"C:\Windows\Explorer.exe /idlist,%I,%L"));
        assert!(!super::is_other_file_manager("  "));
    }
}

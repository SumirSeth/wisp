//! Opens apps and URLs and runs commands through the Windows shell.

use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_NOT_SUPPORTED, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ};
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, SW_SHOWNORMAL};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result, w};

pub(crate) fn has_extension(path: &str, extension: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
}

pub(crate) fn shortcut_file<'a>(id: &'a str, path: Option<&'a str>) -> Option<&'a str> {
    let file = path.unwrap_or(id);
    has_extension(file, "lnk").then_some(file)
}

pub(crate) fn load_shortcut(file: &str) -> Result<IShellLinkW> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(&HSTRING::from(file), STGM_READ)?;
        Ok(link)
    }
}

#[derive(Clone, Debug, Default, Hash, PartialEq)]
pub(crate) struct ShortcutIdentity {
    pub target: Option<String>,
    pub app_id: Option<String>,
}

pub(crate) fn shortcut_identity(file: &str) -> ShortcutIdentity {
    let Ok(link) = load_shortcut(file) else {
        return ShortcutIdentity::default();
    };
    const APP_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid: 5,
    };
    let app_id = link.cast::<IPropertyStore>().ok().and_then(|store| unsafe {
        let mut value = store.GetValue(&APP_ID).ok()?;
        use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
        let text = PropVariantToStringAlloc(&value);
        let _ = PropVariantClear(&mut value);
        crate::util::take_co_string(text.ok()?).filter(|id| !id.is_empty())
    });
    ShortcutIdentity {
        target: link_target(&link).ok().flatten(),
        app_id,
    }
}

fn link_target(link: &IShellLinkW) -> Result<Option<String>> {
    link_text(|buffer| unsafe { link.GetPath(buffer, std::ptr::null_mut(), 0) })
}

fn link_text(read: impl FnOnce(&mut [u16]) -> Result<()>) -> Result<Option<String>> {
    let mut buffer = vec![0u16; 32768];
    read(&mut buffer)?;
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Ok((end != 0).then(|| String::from_utf16_lossy(&buffer[..end])))
}

#[derive(Debug, PartialEq)]
struct ShortcutCommand {
    target: String,
    arguments: Option<String>,
    directory: Option<String>,
    show: i32,
}

fn shortcut_command(file: &str, admin: bool) -> Result<ShortcutCommand> {
    if !admin {
        // Let Windows apply the live shortcut's settings, including its arguments and Start in folder.
        return Ok(ShortcutCommand {
            target: file.into(),
            arguments: None,
            directory: None,
            show: SW_SHOWNORMAL.0,
        });
    }
    let link = load_shortcut(file)?;
    let target = link_target(&link)?
        .filter(|path| has_extension(path, "exe"))
        .ok_or_else(|| windows::core::Error::from_hresult(ERROR_NOT_SUPPORTED.to_hresult()))?;
    unsafe {
        Ok(ShortcutCommand {
            target,
            arguments: link_text(|buffer| link.GetArguments(buffer))?,
            directory: link_text(|buffer| link.GetWorkingDirectory(buffer))?,
            show: link.GetShowCmd()?.0,
        })
    }
}

pub(crate) fn shortcut(file: &str, admin: bool) -> Result<()> {
    let command = shortcut_command(file, admin)?;
    execute_in(
        &command.target,
        command.arguments.as_deref(),
        command.directory.as_deref(),
        if admin { w!("runas") } else { PCWSTR::null() },
        command.show,
    )
}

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

/// Opens Settings, on its welcome page for a first run.
pub fn settings(welcome: bool) -> Result<()> {
    post_settings(if welcome { 4 } else { 0 })
}

/// Opens Settings where updates are installed.
pub fn update_settings() -> Result<()> {
    post_settings(crate::native_settings::GENERAL)
}

/// Opens Settings on `page`, a number from `native_settings`.
pub fn settings_page(page: usize) -> Result<()> {
    post_settings(page)
}

/// Asks the launcher's window to open Settings, through its deferred window
/// message. `page` is the number `native_settings::open` reads. Does nothing
/// if the launcher's window is gone.
fn post_settings(page: usize) -> Result<()> {
    unsafe {
        if let Ok(hwnd) = FindWindowW(crate::channel::LAUNCHER_CLASS, None) {
            PostMessageW(
                Some(hwnd),
                crate::channel::NATIVE_SETTINGS_MESSAGE,
                WPARAM(page),
                LPARAM(0),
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
pub(crate) fn system_tool(relative: &str) -> String {
    let mut buf = [0u16; 260];
    let len = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    let windows = if len > 0 && len < buf.len() {
        String::from_utf16_lossy(&buf[..len])
    } else {
        r"C:\Windows".into()
    };
    format!(r"{windows}\{relative}")
}

pub(crate) fn execute(file: &str, params: Option<&str>, admin: bool) -> Result<()> {
    execute_with_verb(file, params, if admin { w!("runas") } else { w!("open") })
}

fn execute_with_verb(file: &str, params: Option<&str>, verb: PCWSTR) -> Result<()> {
    execute_in(file, params, None, verb, SW_SHOWNORMAL.0)
}

fn execute_in(file: &str, params: Option<&str>, directory: Option<&str>, verb: PCWSTR, show: i32) -> Result<()> {
    let file = HSTRING::from(file);
    let params = params.map(HSTRING::from);
    let directory = directory.map(HSTRING::from);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: verb,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        lpDirectory: directory.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        nShow: show,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
}

/// Identifies user cancellation, including a dismissed UAC prompt.
pub fn is_cancelled(error: &windows::core::Error) -> bool {
    error.code() == ERROR_CANCELLED.to_hresult()
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED;

    #[test]
    fn normal_launch_uses_the_link_and_elevation_reads_its_current_command() {
        let _ole = crate::drag::Ole::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let link_path = dir.path().join("Work profile.lnk");
        let file = link_path.to_str().unwrap();
        let executable = std::env::current_exe().unwrap();
        let target = executable.to_str().unwrap();
        let directory = dir.path().to_str().unwrap();
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap() };
        let persist: IPersistFile = link.cast().unwrap();
        unsafe {
            link.SetPath(&HSTRING::from(target)).unwrap();
            link.SetWorkingDirectory(&HSTRING::from(directory)).unwrap();
            link.SetShowCmd(SW_SHOWMAXIMIZED).unwrap();
        }
        for arguments in [r#"/ini="D:\Work Profile\XYplorer.ini""#, "/ini=D:\\Other.ini"] {
            unsafe {
                link.SetArguments(&HSTRING::from(arguments)).unwrap();
                persist.Save(&HSTRING::from(file), true).unwrap();
            }
            assert_eq!(shortcut_identity(file).target.as_deref(), Some(target));
            assert_eq!(
                shortcut_command(file, false).unwrap(),
                ShortcutCommand {
                    target: file.into(),
                    arguments: None,
                    directory: None,
                    show: SW_SHOWNORMAL.0
                },
            );
            assert_eq!(
                shortcut_command(file, true).unwrap(),
                ShortcutCommand {
                    target: target.into(),
                    arguments: Some(arguments.into()),
                    directory: Some(directory.into()),
                    show: SW_SHOWMAXIMIZED.0,
                },
            );
        }
        std::fs::rename(&link_path, dir.path().join("Moved.lnk")).unwrap();
        assert!(shortcut_command(file, true).is_err());
        assert_eq!(shortcut_identity(file), ShortcutIdentity::default());
        assert_eq!(shortcut_command(file, false).unwrap().target, file);
    }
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

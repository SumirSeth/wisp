//! Looks for previewers in this Windows session and on disk.

use std::env;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_SAM_FLAGS,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::CommandLineToArgvW;
use windows::core::{HSTRING, Owned, PCWSTR, PWSTR, w};

use super::{App, Install, Running};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const PACKAGES_KEY: PCWSTR =
    w!(r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages");
const UNINSTALL_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall");
const QLITE_PATHS: &[(&str, &str)] = &[
    ("LOCALAPPDATA", r"Programs\qlite\qlite.exe"),
    ("LOCALAPPDATA", r"qlite\qlite.exe"),
];
const QUICKLOOK_PATHS: &[(&str, &str)] = &[
    ("LOCALAPPDATA", r"Programs\QuickLook\QuickLook.exe"),
    ("ProgramFiles", r"QuickLook\QuickLook.exe"),
    ("ProgramFiles(x86)", r"QuickLook\QuickLook.exe"),
];

pub(super) fn running() -> Running {
    let mut running = Running::default();
    let Some(session) = session_id(std::process::id()) else {
        return running;
    };
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return running;
        };
        let snapshot = Owned::new(snapshot);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut next = Process32FirstW(*snapshot, &mut entry);
        while next.is_ok() {
            let name = OsString::from_wide(before_nul(&entry.szExeFile));
            if let Some(app) = app_for_image(Path::new(&name))
                && session_id(entry.th32ProcessID) == Some(session)
            {
                match app {
                    App::Qlite if running.qlite.is_none() => {
                        running.qlite =
                            process_image(entry.th32ProcessID).filter(|path| app_for_image(path) == Some(App::Qlite));
                    }
                    App::QuickLook => running.quicklook = true,
                    App::Qlite => {}
                }
            }
            if running.qlite.is_some() && running.quicklook {
                break;
            }
            next = Process32NextW(*snapshot, &mut entry);
        }
    }
    running
}

pub(super) fn pipe_owner(pid: u32) -> Option<App> {
    let session = session_id(std::process::id())?;
    if session_id(pid)? != session {
        return None;
    }
    app_for_image(&process_image(pid)?)
}

fn app_for_image(image: &Path) -> Option<App> {
    let name = image.file_name()?;
    [App::Qlite, App::QuickLook]
        .into_iter()
        .find(|app| name.eq_ignore_ascii_case(app.exe()))
}

fn session_id(pid: u32) -> Option<u32> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(pid, &mut session) }.ok()?;
    Some(session)
}

fn process_image(pid: u32) -> Option<PathBuf> {
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buffer = vec![0u16; 32_768];
        let mut len = buffer.len() as u32;
        QueryFullProcessImageNameW(*process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len).ok()?;
        Some(PathBuf::from(OsString::from_wide(&buffer[..len as usize])))
    }
}

pub(super) fn installed() -> Option<Install> {
    reg_string(HKEY_CURRENT_USER, RUN_KEY, w!("qlite"))
        .and_then(|command| startup_exe(&command))
        .filter(|path| path.is_file())
        .map(|exe| Install::Desktop(App::Qlite, exe))
        .or_else(|| store_install(App::Qlite))
        .or_else(|| desktop_install(App::Qlite, QLITE_PATHS))
        .or_else(|| desktop_install(App::QuickLook, QUICKLOOK_PATHS))
        .or_else(|| quicklook_uninstall_exe().map(|exe| Install::Desktop(App::QuickLook, exe)))
        .or_else(|| store_install(App::QuickLook))
}

fn startup_exe(command: &OsString) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }
    let command = HSTRING::from(command);
    let mut count = 0;
    unsafe {
        let args = CommandLineToArgvW(&command, &mut count);
        if args.is_null() {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide((*args).as_wide()));
        let _ = LocalFree(Some(HLOCAL(args.cast())));
        (path.is_absolute() && app_for_image(&path) == Some(App::Qlite)).then_some(path)
    }
}

fn path_candidates<'a>(
    paths: &'a [(&str, &str)],
    mut root: impl FnMut(&str) -> Option<OsString> + 'a,
) -> impl Iterator<Item = PathBuf> + 'a {
    paths.iter().filter_map(move |(var, relative)| {
        let dir = PathBuf::from(root(var)?);
        dir.is_absolute().then(|| dir.join(relative))
    })
}

fn desktop_install(app: App, paths: &[(&str, &str)]) -> Option<Install> {
    path_candidates(paths, |var| env::var_os(var))
        .find(|path| path.is_file())
        .map(|exe| Install::Desktop(app, exe))
}

fn store_install(app: App) -> Option<Install> {
    let packages = open_key(HKEY_CURRENT_USER, PACKAGES_KEY, KEY_READ)?;
    subkeys(*packages)
        .any(|package| matches_package(&package, app.aumid()))
        .then_some(Install::Store(app))
}

fn matches_package(package: &str, aumid: &str) -> bool {
    let Some(((name, publisher), (package_name, rest))) = aumid
        .split_once('!')
        .and_then(|(family, _)| family.rsplit_once('_'))
        .zip(package.split_once('_'))
    else {
        return false;
    };
    name.eq_ignore_ascii_case(package_name)
        && rest
            .rsplit_once('_')
            .is_some_and(|(_, id)| id.eq_ignore_ascii_case(publisher))
}

fn quicklook_uninstall_exe() -> Option<PathBuf> {
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Some(key) = open_key(root, UNINSTALL_KEY, KEY_READ | view) else {
                continue;
            };
            let exe = subkeys(*key).find_map(|entry| {
                let entry = HSTRING::from(entry);
                let entry = open_key(*key, PCWSTR(entry.as_ptr()), KEY_READ | view)?;
                let name = reg_string(*entry, PCWSTR::null(), w!("DisplayName"))?;
                if !name.to_string_lossy().to_ascii_lowercase().contains("quicklook") {
                    return None;
                }
                let location = reg_string(*entry, PCWSTR::null(), w!("InstallLocation"))?;
                let path = Path::new(location.as_os_str());
                let exe = path.join(App::QuickLook.exe());
                (path.is_absolute() && exe.is_file()).then_some(exe)
            });
            if exe.is_some() {
                return exe;
            }
        }
    }
    None
}

fn open_key(root: HKEY, subkey: PCWSTR, access: REG_SAM_FLAGS) -> Option<Owned<HKEY>> {
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(root, subkey, None, access, &mut key).ok().ok()?;
        Some(Owned::new(key))
    }
}

fn subkeys(key: HKEY) -> impl Iterator<Item = String> {
    (0..).map_while(move |index| {
        // A registry key name can have at most 255 characters.
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        unsafe {
            RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        }
        .ok()
        .ok()?;
        Some(String::from_utf16_lossy(&name[..len as usize]))
    })
}

fn reg_string(key: HKEY, subkey: PCWSTR, name: PCWSTR) -> Option<OsString> {
    let mut size = 0;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    unsafe {
        RegGetValueW(key, subkey, name, flags, None, None, Some(&mut size))
            .ok()
            .ok()?;
        let mut data = vec![0u16; (size as usize).div_ceil(2)];
        RegGetValueW(
            key,
            subkey,
            name,
            flags,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        Some(OsString::from_wide(before_nul(&data)))
    }
}

fn before_nul(units: &[u16]) -> &[u16] {
    units.split(|&unit| unit == 0).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_entry_supplies_only_the_qlite_exe() {
        let command = OsString::from(r#""D:\My Apps\QLITE.exe" --helper"#);
        assert_eq!(startup_exe(&command), Some(PathBuf::from(r"D:\My Apps\QLITE.exe")));
        assert_eq!(startup_exe(&OsString::from("qlite.exe --helper")), None);
        assert_eq!(startup_exe(&OsString::from(r"C:\Other.exe --helper")), None);
    }

    #[test]
    fn desktop_paths_follow_install_order() {
        let root = |var: &str| Some(OsString::from(format!(r"C:\{var}")));
        assert_eq!(
            path_candidates(QLITE_PATHS, root).collect::<Vec<_>>(),
            [
                r"C:\LOCALAPPDATA\Programs\qlite\qlite.exe",
                r"C:\LOCALAPPDATA\qlite\qlite.exe"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(
            path_candidates(QUICKLOOK_PATHS, root).collect::<Vec<_>>(),
            [
                r"C:\LOCALAPPDATA\Programs\QuickLook\QuickLook.exe",
                r"C:\ProgramFiles\QuickLook\QuickLook.exe",
                r"C:\ProgramFiles(x86)\QuickLook\QuickLook.exe"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(path_candidates(QLITE_PATHS, |_| None).count(), 0);
    }

    #[test]
    fn store_lookup_matches_name_and_publisher() {
        assert!(matches_package(
            "DavidMoffatt.qlite_1.0.0.0_x64__cd0sdgdwbqzgm",
            App::Qlite.aumid()
        ));
        assert!(matches_package(
            "21090PaddyXu.QuickLook_4.5.0.0_x64__egxr34yet59cg",
            App::QuickLook.aumid()
        ));
        assert!(!matches_package(
            "DavidMoffatt.qlite.Other_1.0.0.0_x64__cd0sdgdwbqzgm",
            App::Qlite.aumid()
        ));
        assert!(!matches_package(
            "DavidMoffatt.qlite_1.0.0.0_x64__different",
            App::Qlite.aumid()
        ));
    }
}

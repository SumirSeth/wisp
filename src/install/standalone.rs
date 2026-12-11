//! The standalone release's per-user install, before any desktop integration starts.

use std::{
    fs,
    io::{self, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{
            Com::*, LibraryLoader::GetModuleHandleW, Registry::*, SystemInformation::GetSystemDirectoryW, Threading::*,
        },
        UI::{Controls::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{BOOL, HSTRING, Interface, Owned, PCWSTR, w},
};

use crate::{
    channel,
    update::{self, UpdateLock},
};

type Version = [u16; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Installed {
    Here,
    Missing,
    Elsewhere(Option<Version>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    Run,
    Repair,
    OfferInstall,
    Replace,
    CheckForUpdates,
    Uninstall,
    IgnoreUninstall,
}

fn decide(
    bypass: bool,
    uninstall: bool,
    installed: Installed,
    registered: bool,
    own_version: Option<Version>,
) -> Launch {
    match (bypass, uninstall, installed) {
        (true, false, _) => Launch::Run,
        (false, true, Installed::Here) => Launch::Uninstall,
        (_, true, _) => Launch::IgnoreUninstall,
        (false, false, Installed::Here) if registered => Launch::Run,
        (false, false, Installed::Here) => Launch::Repair,
        (false, false, Installed::Missing) => Launch::OfferInstall,
        (false, false, Installed::Elsewhere(Some(version))) if own_version.is_some_and(|own| own > version) => {
            Launch::Replace
        }
        (false, false, Installed::Elsewhere(_)) => Launch::CheckForUpdates,
    }
}

struct Locations {
    exe: PathBuf,
    shortcut: PathBuf,
    uninstall_key: HSTRING,
    run_key: HSTRING,
    settings: PathBuf,
    test_root: Option<PathBuf>,
}

impl Locations {
    fn per_user() -> Result<Self, String> {
        let local = std::env::var_os("LOCALAPPDATA").ok_or("Cannot find your local app data folder.")?;
        let roaming = std::env::var_os("APPDATA").ok_or("Cannot find your roaming app data folder.")?;
        let programs = unsafe {
            let path = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DONT_VERIFY, None)
                .map_err(|e| format!("Cannot find your Start menu folder: {e}"))?;
            crate::util::take_co_string(path).ok_or("Cannot read your Start menu folder.")?
        };
        Ok(Self {
            exe: PathBuf::from(local).join(r"Programs\Wisp\wisp.exe"),
            shortcut: PathBuf::from(programs).join("Wisp.lnk"),
            uninstall_key: HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Wisp"),
            run_key: unsafe { HSTRING::from_wide(crate::system::RUN_KEY.as_wide()) },
            settings: PathBuf::from(roaming).join(channel::DATA_DIR),
            test_root: None,
        })
    }

    #[cfg(any(debug_assertions, feature = "perf-trace"))]
    fn isolated(root: PathBuf) -> Result<Self, String> {
        let root = std::path::absolute(root).map_err(|e| format!("Cannot open the install test root: {e}"))?;
        if !root.is_dir() {
            return Err("The install test root must be an existing directory.".into());
        }
        let id = root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| {
                name.starts_with("wisp-install-") && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            })
            .ok_or("The install test root must be named wisp-install- followed by a unique identifier.")?;
        let key = format!(r"Software\WispInstallTest-{id}");
        Ok(Self {
            exe: root.join(r"installed\wisp.exe"),
            shortcut: root.join(r"Programs\Wisp.lnk"),
            uninstall_key: HSTRING::from(format!(r"{key}\Uninstall")),
            run_key: HSTRING::from(format!(r"{key}\Run")),
            settings: root.join("settings"),
            test_root: Some(root),
        })
    }

    fn lock(&self) -> Result<UpdateLock, String> {
        let test_mutex = self.test_root.as_ref().map(|root| {
            HSTRING::from(format!(
                r"Local\Wisp.InstallTest.{}",
                root.file_name().unwrap().to_string_lossy()
            ))
        });
        let name = test_mutex
            .as_ref()
            .map_or(UpdateLock::NAME, |name| PCWSTR(name.as_ptr()));
        UpdateLock::acquire_named(name, 10_000).ok_or("Another Wisp install or update is running.".into())
    }

    fn registered(&self, version: Option<Version>) -> bool {
        self.shortcut.is_file()
            && read_string(&self.uninstall_key, w!("DisplayName")).is_ok_and(|name| name.is_some())
            && read_string(&self.uninstall_key, w!("DisplayVersion"))
                .is_ok_and(|value| value.is_some_and(|value| value == display_version(version)))
    }

    fn register(&self, version: Option<Version>) -> Result<(), String> {
        if !self.shortcut.is_file() {
            create_shortcut(&self.shortcut, &self.exe)
                .map_err(|e| format!("Cannot create the Start menu shortcut: {e}"))?;
        }
        let quoted = format!("\"{}\"", self.exe.display());
        let version = display_version(version);
        let parent = self.exe.parent().unwrap().to_string_lossy();
        let icon = format!("{quoted},0");
        let uninstall = format!("{quoted} --uninstall");
        let quiet = format!("{uninstall} --quiet");
        let size = fs::metadata(&self.exe).map_err(|e| e.to_string())?.len().div_ceil(1024);
        for (name, value) in [
            (w!("DisplayVersion"), version.as_str()),
            (w!("Publisher"), "Sumir Seth"),
            (w!("DisplayIcon"), &icon),
            (w!("InstallLocation"), &parent),
            (w!("UninstallString"), &uninstall),
            (w!("QuietUninstallString"), &quiet),
        ] {
            set_string(&self.uninstall_key, name, value).map_err(registration_error)?;
        }
        for (name, value) in [
            (w!("EstimatedSize"), size.min(u32::MAX as u64) as u32),
            (w!("NoModify"), 1),
            (w!("NoRepair"), 1),
        ] {
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &self.uninstall_key,
                    name,
                    REG_DWORD.0,
                    Some((&raw const value).cast()),
                    size_of::<u32>() as u32,
                )
            }
            .ok()
            .map_err(registration_error)?;
        }
        // Write DisplayName last so an interrupted initial registration can be repaired.
        set_string(&self.uninstall_key, w!("DisplayName"), "Wisp").map_err(registration_error)
    }

    fn repoint_run(&self) -> Result<(), String> {
        if let Some(command) = read_string(&self.run_key, channel::RUN_VALUE).map_err(registration_error)? {
            let path = command
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&command);
            // Any copy that started with Windows is replaced by the installed one.
            if !same_path(Path::new(path), &self.exe) {
                set_string(
                    &self.run_key,
                    channel::RUN_VALUE,
                    &format!("\"{}\"", self.exe.display()),
                )
                .map_err(registration_error)?;
            }
        }
        Ok(())
    }

    fn unregister(&self) -> Result<(), String> {
        registry_remove(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &self.run_key, channel::RUN_VALUE) })?;
        self.remove_registration()
    }

    fn remove_registration(&self) -> Result<(), String> {
        remove_file(&self.shortcut)?;
        registry_remove(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &self.uninstall_key) })
    }
}

fn registration_error(error: windows::core::Error) -> String {
    format!("Cannot register Wisp in Windows: {error}")
}

fn registry_remove(status: WIN32_ERROR) -> Result<(), String> {
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(());
    }
    status
        .ok()
        .map_err(|e| format!("Cannot remove Wisp's registration: {e}"))
}

fn set_string(key: &HSTRING, name: PCWSTR, value: &str) -> windows::core::Result<()> {
    let value = HSTRING::from(value);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            ((value.len() + 1) * 2) as u32,
        )
        .ok()
    }
}

fn read_string(key: &HSTRING, name: PCWSTR) -> windows::core::Result<Option<String>> {
    let mut bytes = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND || status == ERROR_UNSUPPORTED_TYPE {
        return Ok(None);
    }
    status.ok()?;
    let mut value = vec![0u16; (bytes as usize).div_ceil(2)];
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()?;
    Ok(Some(
        String::from_utf16_lossy(&value[..(bytes as usize / 2)])
            .trim_end_matches('\0')
            .into(),
    ))
}

fn create_shortcut(shortcut: &Path, target: &Path) -> windows::core::Result<()> {
    let _ole = crate::drag::Ole::new()?;
    let parent = shortcut.parent().unwrap();
    fs::create_dir_all(parent)?;
    let temporary = tempfile::Builder::new()
        .suffix(".lnk")
        .tempfile_in(parent)?
        .into_temp_path();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(target.parent().unwrap().as_os_str()))?;
        link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(temporary.as_os_str()), true)?;
    }
    fs::rename(&temporary, shortcut)?;
    Ok(())
}

fn file_version(path: &Path) -> Option<Version> {
    let path = HSTRING::from(path.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut bytes = vec![0u32; (size as usize).div_ceil(4)];
        GetFileVersionInfoW(&path, None, size, bytes.as_mut_ptr().cast()).ok()?;
        let mut info = std::ptr::null_mut();
        let mut len = 0;
        if !VerQueryValueW(bytes.as_ptr().cast(), w!(r"\"), &mut info, &mut len).as_bool()
            || info.is_null()
            || len < size_of::<VS_FIXEDFILEINFO>() as u32
        {
            return None;
        }
        let info = info.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        (info.dwSignature == 0xFEEF04BD).then_some([
            (info.dwFileVersionMS >> 16) as u16,
            info.dwFileVersionMS as u16,
            (info.dwFileVersionLS >> 16) as u16,
            info.dwFileVersionLS as u16,
        ])
    }
}

fn version_text([major, minor, patch, build]: Version) -> String {
    if build == 0 {
        format!("{major}.{minor}.{patch}")
    } else {
        format!("{major}.{minor}.{patch}.{build}")
    }
}

fn display_version(version: Option<Version>) -> String {
    version.map_or_else(|| env!("CARGO_PKG_VERSION").into(), version_text)
}

fn same_path(a: &Path, b: &Path) -> bool {
    super::normalized(a) == super::normalized(b)
        || fs::canonicalize(a)
            .ok()
            .zip(fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| super::normalized(&a) == super::normalized(&b))
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Cannot remove {}: {e}", path.display())),
    }
}

fn test_root() -> Option<PathBuf> {
    #[cfg(any(debug_assertions, feature = "perf-trace"))]
    if let Some(path) = std::env::var_os("WISP_INSTALL_TEST_ROOT") {
        return Some(PathBuf::from(path));
    }
    None
}

fn quiet(args: &[String]) -> bool {
    args.iter().any(|a| a == "--uninstall") && args.iter().any(|a| a == "--quiet")
}

pub fn report_error(args: &[String], error: &str) {
    if test_root().is_some() || quiet(args) {
        eprintln!("{error}");
    } else {
        crate::util::error_box(error);
    }
}

pub fn dispatch(args: &[String]) -> Result<bool, String> {
    let flag = |name: &str| args.iter().any(|a| a == name);
    let uninstall = flag("--uninstall");
    let root = test_root();
    let bypass = cfg!(test)
        || channel::NIGHTLY
        || (cfg!(debug_assertions) && root.is_none())
        || crate::util::perf::hook_on("WISP_CAPTURE")
        || crate::util::perf::hook("WISP_PERF_SCENARIO").is_some()
        || [
            "--capture",
            "--check-updates",
            "--settings-native-preview",
            "--taskbar-watchdog",
            "--quit",
        ]
        .into_iter()
        .any(flag)
        || (flag("--settings") && flag("--config"));
    if bypass {
        // An isolated invocation must never fall through to the desktop app.
        return Ok(
            root.is_some() || decide(true, uninstall, Installed::Missing, false, None) == Launch::IgnoreUninstall
        );
    }
    let source = std::env::current_exe().map_err(|e| format!("Cannot find the Wisp executable: {e}"))?;
    if source
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("wisp-settings.exe"))
        || super::current_manager().is_some()
    {
        return Ok(uninstall || root.is_some());
    }
    let paths = match root {
        #[cfg(any(debug_assertions, feature = "perf-trace"))]
        Some(root) => Locations::isolated(root)?,
        _ => Locations::per_user()?,
    };
    let lock = paths.lock()?;
    let installed = if same_path(&source, &paths.exe) {
        Installed::Here
    } else {
        match fs::metadata(&paths.exe) {
            Ok(_) => Installed::Elsewhere(file_version(&paths.exe)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Installed::Missing,
            Err(e) => return Err(format!("Cannot open the installed Wisp: {e}")),
        }
    };
    let own_version = if uninstall { None } else { file_version(&source) };
    let registered = !uninstall && installed == Installed::Here && paths.registered(own_version);
    let action = decide(false, uninstall, installed, registered, own_version);
    match action {
        Launch::Run | Launch::Repair => {
            if action == Launch::Repair {
                // A Start menu or registry problem should not stop an installed Wisp from opening.
                let _ = paths.register(own_version);
            }
            if let Some(root) = &paths.test_root {
                let event = if flag("--check-updates-now") { "check" } else { "start" };
                let mut log = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(root.join("launch.log"))
                    .map_err(|e| e.to_string())?;
                writeln!(log, "{event}").map_err(|e| e.to_string())?;
                return Ok(true);
            }
            return Ok(false);
        }
        Launch::OfferInstall => {
            if confirm_install(&paths)? {
                install(&paths, &source, own_version, false)?;
            }
        }
        Launch::Replace => install(&paths, &source, own_version, true)?,
        Launch::CheckForUpdates => {
            // The installed app may need the lock for its own startup.
            drop(lock);
            check_installed(&paths)?;
        }
        Launch::Uninstall => {
            let choice = if quiet(args) {
                Some(false)
            } else {
                confirm_uninstall(&paths)?
            };
            if let Some(remove_settings) = choice {
                uninstall_copy(&paths, remove_settings)?;
            }
        }
        Launch::IgnoreUninstall => return Err("Run uninstall from the installed copy of Wisp.".into()),
    }
    Ok(true)
}

fn install(paths: &Locations, source: &Path, version: Option<Version>, replacing: bool) -> Result<(), String> {
    let folder = paths.exe.parent().unwrap();
    fs::create_dir_all(folder).map_err(|e| format!("Cannot create the Wisp folder: {e}"))?;
    let mut source_file = fs::File::open(source).map_err(|e| format!("Cannot open the Wisp download: {e}"))?;
    // Whichever copy is running, even one in another folder, makes way for the installed one.
    let running = if paths.test_root.is_some() { None } else { quit(None)? };
    let result = update::stage_and_swap(&paths.exe, |staged| io::copy(&mut source_file, staged).map(|_| ()));
    if let Err(e) = result {
        if let Some(exe) = &running {
            let _ = update::restart(exe);
        }
        return Err(e);
    }
    let registered = paths.register(version).and_then(|()| {
        if !replacing {
            paths.repoint_run()?;
        }
        Ok(())
    });
    if !replacing && registered.is_err() {
        let _ = paths.remove_registration();
        let _ = remove_file(&paths.exe);
        return registered;
    }
    let result = registered.and_then(|()| update::restart(&paths.exe).map_err(|e| format!("Cannot start Wisp: {e}")));
    if result.is_err() && replacing {
        update::rollback(&paths.exe);
        let _ = paths.register(file_version(&paths.exe));
        if running.is_some() {
            let _ = update::restart(&paths.exe);
        }
    }
    result
}

fn launcher() -> Result<Option<(HWND, Owned<HANDLE>, PathBuf)>, String> {
    unsafe {
        let Ok(hwnd) = FindWindowW(channel::LAUNCHER_CLASS, None) else {
            return Ok(None);
        };
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return Ok(None);
        }
        let process = Owned::new(
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid)
                .map_err(|e| format!("Cannot inspect the running Wisp: {e}"))?,
        );
        let path = crate::migration::process_exe(*process).ok_or("Cannot locate the running Wisp.")?;
        Ok(Some((hwnd, process, path)))
    }
}

/// Asks the running Wisp to quit, only if it runs from `exe` when given, and
/// returns the path it ran from.
fn quit(exe: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let Some((hwnd, process, path)) = launcher()?.filter(|(_, _, path)| exe.is_none_or(|exe| same_path(path, exe)))
    else {
        return Ok(None);
    };
    // An uninstall may have been opened while the running copy is exiting.
    if unsafe { WaitForSingleObject(*process, 0) } == WAIT_OBJECT_0 {
        return Ok(None);
    }
    unsafe {
        PostMessageW(Some(hwnd), crate::messages::WM_APP_QUIT, WPARAM(0), LPARAM(0))
            .map_err(|e| format!("Cannot ask {} to quit: {e}", path.display()))?;
        if WaitForSingleObject(*process, 10_000) != WAIT_OBJECT_0 {
            return Err("Wisp is still running. Quit Wisp and try again.".into());
        }
    }
    Ok(Some(path))
}

fn check_installed(paths: &Locations) -> Result<(), String> {
    let start = || {
        Command::new(&paths.exe)
            .arg("--check-updates-now")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Cannot start the installed Wisp: {e}"))
    };
    if paths.test_root.is_some() {
        return start();
    }
    let send = || -> Result<bool, String> {
        let Some((hwnd, _, path)) = launcher()? else {
            return Ok(false);
        };
        if !same_path(&path, &paths.exe) {
            return Err("Wisp is running from another folder. Quit that copy and try again.".into());
        }
        unsafe {
            PostMessageW(
                Some(hwnd),
                crate::update_notice::MESSAGE,
                WPARAM(crate::update_notice::CHECK_NOW),
                LPARAM(crate::update_notice::INSTALLER_REQUEST),
            )
            .map_err(|e| format!("Cannot ask Wisp to check for updates: {e}"))?;
        }
        Ok(true)
    };
    if send()? {
        return Ok(());
    }
    start()?;
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if send()? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("The installed Wisp did not start.".into())
}

fn uninstall_copy(paths: &Locations, remove_settings: bool) -> Result<(), String> {
    if paths.test_root.is_none() {
        quit(Some(&paths.exe))?;
    }
    let pending = paths
        .exe
        .with_file_name(format!("wisp-uninstall-{}.exe", std::process::id()));
    schedule_delete(&pending)?;
    if remove_settings {
        match fs::remove_dir_all(&paths.settings) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot remove Wisp settings: {e}")),
        }
    }
    let _ = update::cleanup(&paths.exe);
    remove_file(&paths.exe.with_extension("exe.new"))?;
    paths.unregister()?;
    // Give this uninstall its own filename so a later install can safely recreate wisp.exe.
    fs::rename(&paths.exe, pending).map_err(|e| format!("Cannot remove Wisp: {e}"))
}

fn schedule_delete(pending: &Path) -> Result<(), String> {
    let mut system = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut system)) } as usize;
    if len == 0 || len >= system.len() {
        return Err("Cannot find Windows PowerShell to finish removing Wisp.".into());
    }
    let system = PathBuf::from(String::from_utf16_lossy(&system[..len]));
    let shell = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    // Paths go through the environment, so spaces and shell metacharacters stay literal.
    Command::new(shell)
        .current_dir(system)
        .creation_flags(CREATE_NO_WINDOW.0)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"
            $owner = Get-Process -Id ([int]$env:WISP_DELETE_PID) -ErrorAction SilentlyContinue
            if ($owner) { $owner.WaitForExit() }
            $file = $env:WISP_DELETE_FILE
            for ($attempt = 0; $attempt -lt 40; $attempt++) {
                try { [IO.File]::Delete($file); break }
                catch { Start-Sleep -Milliseconds 250 }
            }
            try { [IO.Directory]::Delete([IO.Path]::GetDirectoryName($file)) } catch {}
        "#,
        ])
        .env("WISP_DELETE_PID", std::process::id().to_string())
        .env("WISP_DELETE_FILE", pending)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot schedule removal of Wisp: {e}"))
}

fn confirm_install(paths: &Locations) -> Result<bool, String> {
    if paths.test_root.is_some() {
        return Ok(test_accepts().is_some());
    }
    dialog(
        w!("Install Wisp"),
        w!("Wisp installs for your account. No admin rights needed."),
        w!("Install"),
        PCWSTR::null(),
    )
    .map(|choice| choice.is_some())
}

fn confirm_uninstall(paths: &Locations) -> Result<Option<bool>, String> {
    if paths.test_root.is_some() {
        return Ok(test_accepts());
    }
    dialog(
        w!("Uninstall Wisp"),
        PCWSTR::null(),
        w!("Uninstall"),
        w!("Also remove my Wisp settings"),
    )
}

fn test_accepts() -> Option<bool> {
    #[cfg(any(debug_assertions, feature = "perf-trace"))]
    match std::env::var("WISP_INSTALL_TEST_ACTION").as_deref() {
        Ok("accept") => return Some(false),
        Ok("remove-settings") => return Some(true),
        _ => {}
    }
    None
}

fn dialog(title: PCWSTR, content: PCWSTR, confirm: PCWSTR, checkbox: PCWSTR) -> Result<Option<bool>, String> {
    const CONFIRM: i32 = 100;
    let button = TASKDIALOG_BUTTON {
        nButtonID: CONFIRM,
        pszButtonText: confirm,
    };
    let mut selected = 0;
    let mut checked = BOOL(0);
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hInstance: instance.into(),
            dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT,
            dwCommonButtons: TDCBF_CANCEL_BUTTON,
            pszWindowTitle: w!("Wisp"),
            Anonymous1: TASKDIALOGCONFIG_0 {
                pszMainIcon: PCWSTR(1 as _),
            },
            pszMainInstruction: title,
            pszContent: content,
            cButtons: 1,
            pButtons: &button,
            nDefaultButton: if checkbox.is_null() { CONFIRM } else { IDCANCEL.0 },
            pszVerificationText: checkbox,
            ..Default::default()
        };
        TaskDialogIndirect(&config, Some(&mut selected), None, Some(&mut checked)).map_err(|e| e.to_string())?;
    }
    Ok((selected == CONFIRM).then_some(checked.as_bool()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_decision() {
        let own = Some([0, 10, 1, 0]);
        for (bypass, uninstall, installed, registered, expected) in [
            (true, false, Installed::Missing, false, Launch::Run),
            (true, false, Installed::Here, false, Launch::Run),
            (true, true, Installed::Here, true, Launch::IgnoreUninstall),
            (false, true, Installed::Here, false, Launch::Uninstall),
            (false, true, Installed::Missing, false, Launch::IgnoreUninstall),
            (false, true, Installed::Elsewhere(own), true, Launch::IgnoreUninstall),
            (false, false, Installed::Here, true, Launch::Run),
            (false, false, Installed::Here, false, Launch::Repair),
            (false, false, Installed::Missing, false, Launch::OfferInstall),
            (
                false,
                false,
                Installed::Elsewhere(Some([0, 9, 99, 99])),
                true,
                Launch::Replace,
            ),
            (false, false, Installed::Elsewhere(own), true, Launch::CheckForUpdates),
            (
                false,
                false,
                Installed::Elsewhere(Some([0, 10, 1, 1])),
                true,
                Launch::CheckForUpdates,
            ),
            (false, false, Installed::Elsewhere(None), true, Launch::CheckForUpdates),
        ] {
            assert_eq!(decide(bypass, uninstall, installed, registered, own), expected);
        }
        assert_eq!(
            decide(false, false, Installed::Elsewhere(own), true, None),
            Launch::CheckForUpdates
        );
    }
}

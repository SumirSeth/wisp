//! The standalone release's per-user install, before any desktop integration starts.

use std::{
    ffi::OsString,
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
    core::{BOOL, GUID, HSTRING, Interface, Owned, PCWSTR, w},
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
    Migrate,
    Replace,
    CheckForUpdates,
    Uninstall,
    IgnoreUninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    installed: Installed,
    registered: bool,
    own_version: Option<Version>,
    /// Windows starts this copy with the user, or its own updater just
    /// replaced it, so it moves without asking.
    existing_user: bool,
    /// The user chose to keep using this copy without installing it.
    portable: bool,
}

fn decide(uninstall: bool, state: State) -> Launch {
    match (uninstall, state.installed) {
        (true, Installed::Here) => Launch::Uninstall,
        (true, _) => Launch::IgnoreUninstall,
        (false, Installed::Here) if state.registered => Launch::Run,
        (false, Installed::Here) => Launch::Repair,
        (false, Installed::Missing) if state.portable => Launch::Run,
        (false, Installed::Missing) if state.existing_user => Launch::Migrate,
        (false, Installed::Missing) => Launch::OfferInstall,
        // An installed copy with no readable version is replaced by one that has it.
        (false, Installed::Elsewhere(installed))
            if state
                .own_version
                .is_some_and(|own| installed.is_none_or(|installed| own > installed)) =>
        {
            Launch::Replace
        }
        (false, Installed::Elsewhere(_)) => Launch::CheckForUpdates,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Fresh,
    Migrate,
    Replace,
}

/// Long enough to outlast a Wisp that is exiting after its own update.
const LOCK_WAIT_MS: u32 = 2_000;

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
        // Windows' own absolute paths, whatever the environment says.
        let local = known_folder(&FOLDERID_LocalAppData, "local app data")?;
        let roaming = known_folder(&FOLDERID_RoamingAppData, "roaming app data")?;
        let programs = known_folder(&FOLDERID_Programs, "Start menu")?;
        Ok(Self {
            exe: local.join(r"Programs\Wisp\wisp.exe"),
            shortcut: programs.join("Wisp.lnk"),
            uninstall_key: HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Wisp"),
            run_key: unsafe { HSTRING::from_wide(crate::system::RUN_KEY.as_wide()) },
            settings: roaming.join(channel::DATA_DIR),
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

    /// `None` while another install or update holds the lock.
    fn lock(&self, wait_ms: u32) -> Option<UpdateLock> {
        let test_mutex = self.test_root.as_ref().map(|root| {
            HSTRING::from(format!(
                r"Local\Wisp.InstallTest.{}",
                root.file_name().unwrap().to_string_lossy()
            ))
        });
        let name = test_mutex
            .as_ref()
            .map_or(UpdateLock::NAME, |name| PCWSTR(name.as_ptr()));
        UpdateLock::acquire_named(name, wait_ms)
    }

    fn state(&self, source: &Path, uninstall: bool) -> Result<State, String> {
        let installed = if same_path(source, &self.exe) {
            Installed::Here
        } else {
            match fs::metadata(&self.exe) {
                Ok(_) => Installed::Elsewhere(file_version(&self.exe)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Installed::Missing,
                Err(e) => return Err(format!("Cannot open the installed Wisp: {e}")),
            }
        };
        let own_version = if uninstall { None } else { file_version(source) };
        Ok(State {
            installed,
            registered: !uninstall && installed == Installed::Here && self.registered(own_version),
            // Settings alone are not enough: they outlive an uninstall. Wisp
            // 0.10 restarts an updated copy with no arguments, so the backup
            // its update leaves is the only sign.
            existing_user: !uninstall
                && installed == Installed::Missing
                && (self
                    .run_target()
                    .is_ok_and(|target| target.is_some_and(|target| same_path(&target, source)))
                    || just_updated(source, own_version)),
            portable: !uninstall && installed == Installed::Missing && self.is_portable(source),
            own_version,
        })
    }

    fn portable_list(&self) -> PathBuf {
        self.settings.join("portable.txt")
    }

    fn is_portable(&self, source: &Path) -> bool {
        fs::read_to_string(self.portable_list())
            .is_ok_and(|list| list.lines().any(|line| same_path(Path::new(line.trim()), source)))
    }

    fn keep_portable(&self, source: &Path) -> io::Result<()> {
        fs::create_dir_all(&self.settings)?;
        let mut list = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.portable_list())?;
        writeln!(list, "{}", source.display())
    }

    /// The Start menu shortcut is not part of this: once removed, it stays
    /// removed until the next version registers.
    fn registered(&self, version: Option<Version>) -> bool {
        read_string(&self.uninstall_key, w!("DisplayName")).is_ok_and(|name| name.is_some())
            && read_string(&self.uninstall_key, w!("DisplayVersion"))
                .is_ok_and(|value| value.is_some_and(|value| value == display_version(version)))
    }

    /// A repair keeps a shortcut that already opens the installed Wisp.
    fn register(&self, version: Option<Version>, repair: bool) -> Result<(), String> {
        if !repair || !shortcut_target(&self.shortcut).is_some_and(|target| same_path(&target, &self.exe)) {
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

    fn run_command(&self) -> Result<Option<String>, String> {
        read_string(&self.run_key, channel::RUN_VALUE).map_err(registration_error)
    }

    /// The executable that starts with Windows under Wisp's name.
    fn run_target(&self) -> Result<Option<PathBuf>, String> {
        Ok(self.run_command()?.map(|command| {
            let path = match command.strip_prefix('"') {
                Some(quoted) => quoted.split('"').next().unwrap_or(quoted),
                None => &command,
            };
            PathBuf::from(path)
        }))
    }

    fn set_run_command(&self, command: &str) -> Result<(), String> {
        set_string(&self.run_key, channel::RUN_VALUE, command).map_err(registration_error)
    }

    fn repoint_run(&self) -> Result<(), String> {
        // Any copy that started with Windows is replaced by the installed one.
        if self.run_target()?.is_some_and(|target| !same_path(&target, &self.exe)) {
            self.set_run_command(&format!("\"{}\"", self.exe.display()))?;
        }
        Ok(())
    }

    fn unregister(&self) -> Result<(), String> {
        // Another copy that starts with Windows keeps doing so.
        if self.run_target()?.is_some_and(|target| same_path(&target, &self.exe)) {
            registry_remove(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &self.run_key, channel::RUN_VALUE) })?;
        }
        self.remove_registration()
    }

    fn remove_registration(&self) -> Result<(), String> {
        // A shortcut of the same name that opens something else is not Wisp's to remove.
        if shortcut_target(&self.shortcut).is_some_and(|target| same_path(&target, &self.exe)) {
            remove_file(&self.shortcut)?;
        }
        registry_remove(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &self.uninstall_key) })
    }

    /// Lets this process become the desktop app. An isolated one only notes it.
    fn run_in_place(&self, event: &str) -> Result<bool, String> {
        let Some(root) = &self.test_root else {
            return Ok(false);
        };
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("launch.log"))
            .map_err(|e| e.to_string())?;
        // One write, so two isolated processes never share a line.
        log.write_all(format!("{event}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Asks whichever Wisp is running to quit, and returns where it ran from.
    fn quit_running(&self) -> Result<Option<PathBuf>, String> {
        if self.test_root.is_none() {
            return quit(None);
        }
        #[cfg(any(debug_assertions, feature = "perf-trace"))]
        if let Some(path) = std::env::var_os("WISP_INSTALL_TEST_RUNNING") {
            return Ok(Some(PathBuf::from(path)));
        }
        Ok(None)
    }

    fn restart_previous(&self, exe: &Path) {
        if self.test_root.is_some() {
            let _ = self.run_in_place(&format!("restart {}", exe.display()));
        } else {
            let _ = update::restart(exe);
        }
    }
}

fn known_folder(id: &GUID, name: &str) -> Result<PathBuf, String> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None)
            .map_err(|e| format!("Cannot find your {name} folder: {e}"))?;
        crate::util::take_co_string(path)
            .map(PathBuf::from)
            .ok_or_else(|| format!("Cannot read your {name} folder."))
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
    fs::create_dir_all(shortcut.parent().unwrap())?;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(target.parent().unwrap().as_os_str()))?;
        link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(shortcut.as_os_str()), true)
    }
}

/// Where a shortcut points, without asking Windows to search for a moved target.
fn shortcut_target(shortcut: &Path) -> Option<PathBuf> {
    if !shortcut.is_file() {
        return None;
    }
    let _ole = crate::drag::Ole::new().ok()?;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>()
            .ok()?
            .Load(&HSTRING::from(shortcut.as_os_str()), STGM_READ)
            .ok()?;
        let mut path = [0u16; 1024];
        link.GetPath(&mut path, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .ok()?;
        let len = path.iter().position(|c| *c == 0)?;
        (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&path[..len])))
    }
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

/// An in-place update leaves the previous, older Wisp beside the new one.
fn just_updated(source: &Path, version: Option<Version>) -> bool {
    let backup = suffixed(source, ".old");
    fs::symlink_metadata(&backup).is_ok_and(|meta| meta.file_type().is_file())
        && file_version(&backup)
            .zip(version)
            .is_some_and(|(backup, version)| backup < version)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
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

/// An isolated run keeps its panics out of the real Wisp log.
pub fn isolated() -> bool {
    test_root().is_some()
}

pub fn report_error(args: &[String], error: &str) {
    if test_root().is_some() || quiet(args) {
        eprintln!("{error}");
    } else {
        crate::util::error_box(error);
    }
}

/// Whether this exe runs from a folder an installer put it in: our own
/// `Programs\Wisp*` folders, or Scoop and winget.
pub fn installed_location() -> bool {
    if super::current_manager().is_some() {
        return true;
    }
    let (Ok(exe), Ok(local)) = (
        std::env::current_exe(),
        known_folder(&FOLDERID_LocalAppData, "local app data"),
    ) else {
        return false;
    };
    let Some(folder) = exe.parent() else {
        return false;
    };
    let programs = local.join("Programs");
    folder
        .parent()
        .is_some_and(|parent| parent.as_os_str().eq_ignore_ascii_case(programs.as_os_str()))
        && folder
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.get(..4))
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("wisp"))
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
    let source = std::env::current_exe().map_err(|e| format!("Cannot find the Wisp executable: {e}"))?;
    if bypass
        || source
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("wisp-settings.exe"))
        || super::current_manager().is_some()
    {
        // Uninstall is for the installed copy, and an isolated invocation
        // must never fall through to the desktop app.
        return Ok(uninstall || root.is_some());
    }
    let paths = match root {
        #[cfg(any(debug_assertions, feature = "perf-trace"))]
        Some(root) => Locations::isolated(root)?,
        _ => Locations::per_user()?,
    };
    let started = if flag("--check-updates-now") { "check" } else { "start" };
    // Decided without the lock, so a plain start never waits on an update
    // and no dialog is open while the lock is held.
    let first = decide(uninstall, paths.state(&source, uninstall)?);
    let mut remove_settings = false;
    match first {
        Launch::Run => return paths.run_in_place(started),
        Launch::CheckForUpdates => return check_installed(&paths).map(|()| true),
        Launch::IgnoreUninstall => return Err("Run uninstall from the installed copy of Wisp.".into()),
        // Opened with arguments, it serves a Wisp already running from here.
        Launch::OfferInstall if args.len() > 1 => return paths.run_in_place(started),
        Launch::OfferInstall => match confirm_install(&paths)? {
            Choice::Install => {}
            Choice::Portable => {
                // Not being remembered only means the question comes back.
                let _ = paths.keep_portable(&source);
                return paths.run_in_place(started);
            }
            Choice::Cancel => return Ok(true),
        },
        Launch::Uninstall => {
            let choice = if quiet(args) {
                Some(false)
            } else {
                confirm_uninstall(&paths)?
            };
            match choice {
                Some(choice) => remove_settings = choice,
                None => return Ok(true),
            }
        }
        // A copy opened with arguments, say for its Settings, belongs to a
        // Wisp that is running from here. It moves on a plain start.
        Launch::Migrate if args.len() > 1 => return paths.run_in_place(started),
        Launch::Repair | Launch::Migrate | Launch::Replace => {}
    }
    let Some(lock) = paths.lock(if first == Launch::Repair { 0 } else { LOCK_WAIT_MS }) else {
        // Another install or update is at work and will finish the job. A
        // copy that is already someone's Wisp still opens.
        return match first {
            Launch::Repair | Launch::Migrate => paths.run_in_place(started),
            _ => Ok(true),
        };
    };
    // That other install may have changed everything while the dialog was open.
    let state = paths.state(&source, uninstall)?;
    match decide(uninstall, state) {
        Launch::Run => return paths.run_in_place(started),
        Launch::Repair => {
            // A Start menu or registry problem should not stop an installed Wisp from opening.
            let _ = paths.register(state.own_version, true);
            return paths.run_in_place(started);
        }
        Launch::OfferInstall if first == Launch::OfferInstall => {
            install(&paths, &source, state.own_version, Mode::Fresh)?;
        }
        // The installed copy went away while this one waited; nobody agreed to install.
        Launch::OfferInstall => {}
        Launch::Migrate => {
            if migrate(&paths, &source, state.own_version).is_err() {
                // An existing Wisp keeps working from its old folder.
                drop(lock);
                return paths.run_in_place("fallback");
            }
        }
        Launch::Replace => install(&paths, &source, state.own_version, Mode::Replace)?,
        Launch::CheckForUpdates => {
            // The installed app may need the lock for its own startup.
            drop(lock);
            check_installed(&paths)?;
        }
        Launch::Uninstall => uninstall_copy(&paths, remove_settings)?,
        Launch::IgnoreUninstall => return Err("Run uninstall from the installed copy of Wisp.".into()),
    }
    Ok(true)
}

fn install(paths: &Locations, source: &Path, version: Option<Version>, mode: Mode) -> Result<(), String> {
    let folder = paths.exe.parent().unwrap();
    let mut source_file = fs::File::open(source).map_err(|e| format!("Cannot open the Wisp download: {e}"))?;
    let run_before = paths.run_command();
    // Whichever copy is running, even one in another folder, makes way for the installed one.
    let running = paths.quit_running()?;
    fs::create_dir_all(folder).map_err(|e| format!("Cannot create the Wisp folder: {e}"))?;
    let _ = stale_uninstallers(folder);
    let swapped = update::stage_and_swap(&paths.exe, |staged| io::copy(&mut source_file, staged).map(|_| ()));
    let result = swapped.clone().and_then(|()| {
        paths.register(version, false)?;
        paths.repoint_run()?;
        update::restart(&paths.exe).map_err(|e| format!("Cannot start Wisp: {e}"))
    });
    if result.is_err() {
        if swapped.is_ok() && mode == Mode::Replace {
            update::rollback(&paths.exe);
            let _ = paths.register(file_version(&paths.exe), false);
        } else if swapped.is_ok() {
            // Nothing of a failed first install stays behind.
            let _ = paths.remove_registration();
            if let Ok(Some(command)) = &run_before {
                let _ = paths.set_run_command(command);
            }
            let _ = remove_file(&paths.exe);
            let _ = fs::remove_dir(folder);
        }
        // The Wisp that made way comes back. A migrating copy opens itself instead.
        if mode != Mode::Migrate
            && let Some(exe) = &running
        {
            paths.restart_previous(exe);
        }
    }
    result
}

/// Moves an existing user's Wisp into the install folder, then removes the old copy.
fn migrate(paths: &Locations, source: &Path, version: Option<Version>) -> Result<(), String> {
    install(paths, source, version, Mode::Migrate)?;
    // The installed copy is open now, so nothing left behind may fail this launch.
    let _ = update::cleanup(source);
    let mut leftover = vec![source.to_path_buf()];
    for backup in [suffixed(source, ".old"), suffixed(source, ".new")] {
        if fs::symlink_metadata(&backup).is_ok_and(|meta| meta.file_type().is_file()) && remove_file(&backup).is_err() {
            leftover.push(backup);
        }
    }
    // Only a folder made for Wisp goes, and only once it is empty.
    let folder = source.parent().filter(|folder| {
        folder
            .file_name()
            .is_some_and(|name| name.to_string_lossy().to_ascii_lowercase().starts_with("wisp"))
    });
    let _ = schedule_delete(&leftover, folder);
    Ok(())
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
            .current_dir(paths.exe.parent().unwrap())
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

/// Removes uninstallers an earlier attempt left behind, and returns those still in use.
fn stale_uninstallers(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("wisp-uninstall-")
                && name.ends_with(".exe")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|entry| entry.path())
        .filter(|path| fs::remove_file(path).is_err())
        .collect()
}

fn uninstall_copy(paths: &Locations, remove_settings: bool) -> Result<(), String> {
    if paths.test_root.is_none() {
        quit(Some(&paths.exe))?;
    }
    let folder = paths.exe.parent().unwrap();
    let _ = update::cleanup(&paths.exe);
    remove_file(&suffixed(&paths.exe, ".new"))?;
    let mut pending = stale_uninstallers(folder);
    let run_before = paths.run_command();
    paths.unregister()?;
    // Give this uninstall its own filename so a later install can safely recreate wisp.exe.
    let renamed = paths
        .exe
        .with_file_name(format!("wisp-uninstall-{}.exe", std::process::id()));
    if let Err(e) = fs::rename(&paths.exe, &renamed) {
        // Still installed, so it stays listed in Windows.
        let _ = paths.register(file_version(&paths.exe), false);
        if let Ok(Some(command)) = &run_before {
            let _ = paths.set_run_command(command);
        }
        return Err(format!("Cannot remove Wisp: {e}"));
    }
    pending.push(renamed);
    let scheduled = schedule_delete(&pending, Some(folder));
    // Settings go last: by now nothing else can fail and leave Wisp installed without them.
    if remove_settings {
        match fs::remove_dir_all(&paths.settings) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot remove Wisp settings: {e}")),
        }
    }
    scheduled
}

/// Deletes `files` once this process has exited, then `folder` if that left it empty.
fn schedule_delete(files: &[PathBuf], folder: Option<&Path>) -> Result<(), String> {
    let mut system = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut system)) } as usize;
    if len == 0 || len >= system.len() {
        return Err("Cannot find Windows PowerShell to finish removing Wisp.".into());
    }
    let system = PathBuf::from(String::from_utf16_lossy(&system[..len]));
    let shell = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    // `|` cannot appear in a Windows path.
    let mut list = OsString::new();
    for (index, file) in files.iter().enumerate() {
        if index > 0 {
            list.push("|");
        }
        list.push(file);
    }
    // Paths go through the environment, so spaces and shell metacharacters stay
    // literal. Cmdlets only: .NET calls fail where Windows restricts PowerShell
    // to Constrained Language mode.
    Command::new(shell)
        .current_dir(system)
        .creation_flags(CREATE_NO_WINDOW.0)
        .args(["-NoProfile", "-NonInteractive", "-Command", DELETE_SCRIPT])
        .env("WISP_DELETE_PID", std::process::id().to_string())
        .env("WISP_DELETE_FILES", list)
        .env("WISP_DELETE_FOLDER", folder.map_or(OsString::new(), OsString::from))
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot schedule removal of Wisp: {e}"))
}

// Without -Recurse, Remove-Item never takes a folder that still holds anything.
const DELETE_SCRIPT: &str = r"
    Wait-Process -Id $env:WISP_DELETE_PID -Timeout 30 -ErrorAction SilentlyContinue
    foreach ($file in $env:WISP_DELETE_FILES -split '\|') {
        for ($attempt = 0; $attempt -lt 40; $attempt++) {
            Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue
            if (-not (Test-Path -LiteralPath $file)) { break }
            Start-Sleep -Milliseconds 250
        }
    }
    $folder = $env:WISP_DELETE_FOLDER
    if ($folder -and -not (Get-ChildItem -LiteralPath $folder -Force -ErrorAction SilentlyContinue | Select-Object -First 1)) {
        Remove-Item -LiteralPath $folder -ErrorAction SilentlyContinue
    }
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Install,
    Portable,
    Cancel,
}

fn confirm_install(paths: &Locations) -> Result<Choice, String> {
    let selected = if paths.test_root.is_some() {
        test_install_choice()
    } else {
        dialog(
            w!("Install Wisp"),
            w!("Wisp installs for your account. No admin rights needed."),
            w!("Install"),
            w!("Use without installing"),
            PCWSTR::null(),
        )?
        .0
    };
    Ok(match selected {
        CONFIRM => Choice::Install,
        SECOND => Choice::Portable,
        _ => Choice::Cancel,
    })
}

fn test_install_choice() -> i32 {
    #[cfg(any(debug_assertions, feature = "perf-trace"))]
    match std::env::var("WISP_INSTALL_TEST_ACTION").as_deref() {
        Ok("accept") => return CONFIRM,
        Ok("portable") => return SECOND,
        _ => {}
    }
    IDCANCEL.0
}

fn confirm_uninstall(paths: &Locations) -> Result<Option<bool>, String> {
    if paths.test_root.is_some() {
        return Ok(test_accepts());
    }
    let (selected, checked) = dialog(
        w!("Uninstall Wisp"),
        PCWSTR::null(),
        w!("Uninstall"),
        PCWSTR::null(),
        w!("Also remove my Wisp settings"),
    )?;
    Ok((selected == CONFIRM).then_some(checked))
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

const CONFIRM: i32 = 100;
const SECOND: i32 = 101;

/// Returns the button chosen and whether the checkbox was ticked.
fn dialog(
    title: PCWSTR,
    content: PCWSTR,
    confirm: PCWSTR,
    second: PCWSTR,
    checkbox: PCWSTR,
) -> Result<(i32, bool), String> {
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: CONFIRM,
            pszButtonText: confirm,
        },
        TASKDIALOG_BUTTON {
            nButtonID: SECOND,
            pszButtonText: second,
        },
    ];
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
            cButtons: if second.is_null() { 1 } else { 2 },
            pButtons: buttons.as_ptr(),
            nDefaultButton: if checkbox.is_null() { CONFIRM } else { IDCANCEL.0 },
            pszVerificationText: checkbox,
            ..Default::default()
        };
        TaskDialogIndirect(&config, Some(&mut selected), None, Some(&mut checked)).map_err(|e| e.to_string())?;
    }
    Ok((selected, checked.as_bool()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_decision() {
        let own = Some([0, 10, 1, 0]);
        let older = Installed::Elsewhere(Some([0, 9, 99, 99]));
        let newer = Installed::Elsewhere(Some([0, 10, 1, 1]));
        for (uninstall, installed, registered, existing_user, expected) in [
            (true, Installed::Here, false, false, Launch::Uninstall),
            (true, Installed::Missing, false, true, Launch::IgnoreUninstall),
            (true, Installed::Elsewhere(own), true, false, Launch::IgnoreUninstall),
            (false, Installed::Here, true, false, Launch::Run),
            (false, Installed::Here, false, true, Launch::Repair),
            (false, Installed::Missing, false, false, Launch::OfferInstall),
            (false, Installed::Missing, false, true, Launch::Migrate),
            (false, older, true, false, Launch::Replace),
            (false, older, true, true, Launch::Replace),
            (false, Installed::Elsewhere(None), true, false, Launch::Replace),
            (false, Installed::Elsewhere(own), true, true, Launch::CheckForUpdates),
            (false, newer, true, false, Launch::CheckForUpdates),
        ] {
            let state = State {
                installed,
                registered,
                own_version: own,
                existing_user,
                portable: false,
            };
            assert_eq!(decide(uninstall, state), expected, "{state:?}");
        }
        // A copy kept portable runs as it is, even when it starts with
        // Windows, until an installed copy exists.
        for (uninstall, installed, existing_user, expected) in [
            (false, Installed::Missing, false, Launch::Run),
            (false, Installed::Missing, true, Launch::Run),
            (true, Installed::Missing, false, Launch::IgnoreUninstall),
            (false, older, false, Launch::Replace),
            (false, Installed::Elsewhere(own), false, Launch::CheckForUpdates),
        ] {
            let state = State {
                installed,
                registered: false,
                own_version: own,
                existing_user,
                portable: true,
            };
            assert_eq!(decide(uninstall, state), expected, "{state:?}");
        }
        for installed in [Installed::Elsewhere(own), Installed::Elsewhere(None)] {
            let state = State {
                installed,
                registered: true,
                own_version: None,
                existing_user: false,
                portable: false,
            };
            assert_eq!(decide(false, state), Launch::CheckForUpdates);
        }
    }
}

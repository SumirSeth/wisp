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
        Security::{Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
        Storage::FileSystem::*,
        System::{
            Com::*, LibraryLoader::GetModuleHandleW, Registry::*, SystemInformation::GetSystemDirectoryW, Threading::*,
        },
        UI::{Controls::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{BOOL, GUID, HSTRING, Interface, Owned, PCWSTR, PWSTR, w},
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

/// What the person asked for by starting this copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Intent {
    /// A plain start, from a shortcut, the download or Windows sign-in.
    Start,
    /// A start with arguments, which serves a Wisp already running from here.
    Open,
    /// `--install`, from the button in Settings.
    Install,
    /// `--uninstall`, from Settings → Apps.
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    Run,
    Repair,
    OfferInstall,
    Install,
    Replace,
    OpenInstalled,
    Uninstall,
    IgnoreUninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    installed: Installed,
    registered: bool,
    own_version: Option<Version>,
    /// The person chose to use this copy without installing it.
    portable: bool,
}

/// Installing is always the person's choice: once a copy is installed it
/// is the one that runs, and any other copy only hands over to it.
fn decide(intent: Intent, state: State) -> Launch {
    match (intent, state.installed) {
        (Intent::Uninstall, Installed::Here) => Launch::Uninstall,
        (Intent::Uninstall, _) => Launch::IgnoreUninstall,
        (_, Installed::Here) if state.registered => Launch::Run,
        (_, Installed::Here) => Launch::Repair,
        (Intent::Open, _) => Launch::Run,
        // An installed copy with no readable version is replaced by one that has it.
        (_, Installed::Elsewhere(installed))
            if state
                .own_version
                .is_some_and(|own| installed.is_none_or(|installed| own > installed)) =>
        {
            Launch::Replace
        }
        (_, Installed::Elsewhere(_)) => Launch::OpenInstalled,
        (Intent::Install, Installed::Missing) => Launch::Install,
        (Intent::Start, Installed::Missing) if state.portable => Launch::Run,
        (Intent::Start, Installed::Missing) => Launch::OfferInstall,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Fresh,
    Replace,
}

/// Long enough to outlast a Wisp that is exiting after its own update.
const LOCK_WAIT_MS: u32 = 2_000;

/// Windows starts "Run as administrator" as the administrator who approved it,
/// which need not be the signed-in person. Wisp installs for whoever opened it.
const ANOTHER_USER: &str = "Wisp was opened with Run as administrator under another account, so it would install for that account, not yours. Close it and open Wisp normally: it installs for your account without administrator rights.";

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

    /// Points an existing entry to the installed copy, or adds one for a new user.
    /// Returns whether it added an entry so a failed install can remove it.
    fn register_startup(&self, new_user: bool) -> Result<bool, String> {
        let target = self.run_target()?;
        if target.as_ref().map_or(new_user, |target| !same_path(target, &self.exe)) {
            self.set_run_command(&format!("\"{}\"", self.exe.display()))?;
            return Ok(target.is_none());
        }
        Ok(false)
    }

    /// Points the entry to `exe` when the copy it names is gone, such as a
    /// portable Wisp that moved. A command someone wrote by hand stays.
    fn repair_startup(&self, exe: &Path) -> Result<(), String> {
        let Some(command) = self.run_command()? else {
            return Ok(());
        };
        let plain = command.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
        let moved = plain.map(Path::new).is_some_and(|target| {
            // An entry Windows cannot check, such as one without access, stays too.
            target.is_absolute() && matches!(target.try_exists(), Ok(false))
        });
        if moved {
            self.set_run_command(&format!("\"{}\"", exe.display()))?;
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
        {
            if let Some(path) = std::env::var_os("WISP_INSTALL_TEST_RUNNING") {
                return Ok(Some(PathBuf::from(path)));
            }
            // A stand-in Wisp window, quit for real, but only if it runs from this path.
            if let Some(path) = std::env::var_os("WISP_INSTALL_TEST_QUIT") {
                return quit(Some(Path::new(&path)));
            }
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

/// The account a process runs as, as a SID string.
fn process_user(process: HANDLE) -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let token = Owned::new(token);
        let mut bytes = 0;
        let _ = GetTokenInformation(*token, TokenUser, None, 0, &mut bytes);
        if bytes < size_of::<TOKEN_USER>() as u32 {
            return None;
        }
        // Align the buffer for TOKEN_USER, which comes before the SID bytes.
        let mut user = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(*token, TokenUser, Some(user.as_mut_ptr().cast()), bytes, &mut bytes).ok()?;
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut string = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut string).ok()?;
        let result = string.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(string.0.cast())));
        result
    }
}

/// The account that owns the desktop's shell.
fn shell_user() -> Option<String> {
    unsafe {
        let window = GetShellWindow();
        if window.is_invalid() {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        process_user(*process)
    }
}

/// Whether the person at the desktop is a different account than this process,
/// as when another administrator approved an elevation.
fn opened_by_another_user() -> bool {
    #[cfg(any(debug_assertions, feature = "perf-trace"))]
    if test_root().is_some() {
        return std::env::var_os("WISP_INSTALL_TEST_OTHER_USER").is_some();
    }
    match (process_user(unsafe { GetCurrentProcess() }), shell_user()) {
        (Some(own), Some(shell)) => !own.eq_ignore_ascii_case(&shell),
        _ => false,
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

/// Settings offers to install a copy that is not installed, when no
/// installed copy exists yet.
pub fn can_install() -> bool {
    !cfg!(debug_assertions)
        && !channel::NIGHTLY
        && !installed_location()
        && !opened_by_another_user()
        && Locations::per_user().is_ok_and(|paths| !paths.exe.exists())
}

/// Installs the running copy from Settings. The new process closes this one.
pub fn install_from_settings() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Command::new(exe)
        .arg("--install")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot start the install: {e}"))
}

/// Keeps **Start with Windows** working after this copy moved.
pub fn repair_startup() {
    // A development build must not take over the real entry.
    if cfg!(debug_assertions) {
        return;
    }
    let result = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| {
        let scoop = std::env::var_os("SCOOP").map(PathBuf::from);
        Locations::per_user()?.repair_startup(&super::autostart_path(&exe, scoop.as_deref()))
    });
    if let Err(error) = result {
        eprintln!("Start with Windows: {error}");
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
    let mut intent = if uninstall {
        Intent::Uninstall
    } else if flag("--install") {
        Intent::Install
    } else if args.len() > 1 {
        Intent::Open
    } else {
        Intent::Start
    };
    // Decided without the lock, so a plain start never waits on an update
    // and no dialog is open while the lock is held.
    let first = decide(intent, paths.state(&source, uninstall)?);
    let another_user = opened_by_another_user();
    let mut remove_settings = false;
    match first {
        Launch::Run => return paths.run_in_place(started),
        Launch::OpenInstalled => return check_installed(&paths, flag("--no-plugins")).map(|()| true),
        Launch::IgnoreUninstall => return Err("Run uninstall from the installed copy of Wisp.".into()),
        // Installing from an elevated copy of another account would put Wisp
        // in that account's profile, where the person who downloaded it cannot use it.
        Launch::OfferInstall if another_user => {
            if !notice_another_user(&paths)? {
                return Ok(true);
            }
            return paths.run_in_place(started);
        }
        Launch::OfferInstall => match confirm_install(&paths)? {
            Choice::Install => intent = Intent::Install,
            Choice::Portable => {
                // Not being remembered only means the question comes back.
                let _ = paths.keep_portable(&source);
                return paths.run_in_place(started);
            }
            // Wisp still opens this once; the question comes back next time.
            Choice::Cancel => return paths.run_in_place(started),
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
        Launch::Repair | Launch::Install | Launch::Replace if another_user => {
            return Err(ANOTHER_USER.into());
        }
        Launch::Repair | Launch::Install | Launch::Replace => {}
    }
    // Someone who answered the question still gets a Wisp if installing fails.
    let accepted = first == Launch::OfferInstall;
    let busy = "Another install or update is running. Try again when it is done.";
    let Some(lock) = paths.lock(if first == Launch::Repair { 0 } else { LOCK_WAIT_MS }) else {
        // Another install or update is at work and will finish the job.
        return match first {
            Launch::Repair => paths.run_in_place(started),
            _ if accepted => {
                report_error(args, busy);
                paths.run_in_place(started)
            }
            _ if flag("--install") => Err(busy.into()),
            _ => Ok(true),
        };
    };
    // That other install may have changed everything while the dialog was open.
    let state = paths.state(&source, uninstall)?;
    match decide(intent, state) {
        Launch::Run => return paths.run_in_place(started),
        Launch::Repair => {
            // A Start menu or registry problem should not stop an installed Wisp from opening.
            let _ = paths.register(state.own_version, true);
            return paths.run_in_place(started);
        }
        Launch::Install => {
            if let Err(error) = install(&paths, &source, state.own_version, Mode::Fresh) {
                if !accepted {
                    return Err(error);
                }
                report_error(args, &error);
                drop(lock);
                return paths.run_in_place(started);
            }
        }
        Launch::Replace => install(&paths, &source, state.own_version, Mode::Replace)?,
        // The installed copy went away while this one waited; nobody agreed to install.
        Launch::OfferInstall => {}
        Launch::OpenInstalled => {
            // The installed app may need the lock for its own startup.
            drop(lock);
            check_installed(&paths, flag("--no-plugins"))?;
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
    fs::create_dir_all(folder).map_err(|e| format!("Cannot create the Wisp folder: {e}"))?;
    // Whichever copy is running, even one in another folder, makes way for the installed one.
    let running = paths.quit_running().inspect_err(|_| {
        if mode == Mode::Fresh {
            let _ = fs::remove_dir(folder);
        }
    })?;
    let _ = stale_uninstallers(folder);
    let swapped = update::stage_and_swap(&paths.exe, |staged| io::copy(&mut source_file, staged).map(|_| ()));
    let mut added_run = false;
    let result = swapped.clone().and_then(|()| {
        paths.register(version, false)?;
        let new_user = mode == Mode::Fresh && matches!(paths.settings.join("config.toml").try_exists(), Ok(false));
        added_run = paths.register_startup(new_user)?;
        update::restart(&paths.exe).map_err(|e| format!("Cannot start Wisp: {e}"))
    });
    if result.is_err() {
        if swapped.is_ok() && mode == Mode::Replace {
            update::rollback(&paths.exe);
            let _ = paths.register(file_version(&paths.exe), false);
        } else if swapped.is_ok() {
            // Nothing of a failed first install stays behind.
            if added_run {
                let _ = paths.unregister();
            } else {
                let _ = paths.remove_registration();
            }
            let _ = remove_file(&paths.exe);
        }
        if let Ok(Some(command)) = &run_before {
            let _ = paths.set_run_command(command);
        }
        if mode == Mode::Fresh {
            let _ = fs::remove_dir(folder);
        }
        // The Wisp that made way comes back.
        if let Some(exe) = &running {
            paths.restart_previous(exe);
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

fn check_installed(paths: &Locations, no_plugins: bool) -> Result<(), String> {
    let start = || {
        let mut cmd = Command::new(&paths.exe);
        cmd.current_dir(paths.exe.parent().unwrap()).arg("--check-updates-now");
        if no_plugins {
            cmd.arg("--no-plugins");
        }
        cmd.spawn()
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

/// Says why this elevated copy will not install, and returns whether the
/// person chose to open Wisp in place. Cancel or closing opens nothing.
fn notice_another_user(paths: &Locations) -> Result<bool, String> {
    if paths.test_root.is_some() {
        eprintln!("{ANOTHER_USER}");
        return Ok(test_install_choice() == CONFIRM);
    }
    let message = HSTRING::from(ANOTHER_USER);
    Ok(dialog(
        w!("Install Wisp"),
        PCWSTR(message.as_ptr()),
        w!("Open Wisp"),
        PCWSTR::null(),
        PCWSTR::null(),
    )?
    .0 == CONFIRM)
}

fn confirm_install(paths: &Locations) -> Result<Choice, String> {
    let selected = if paths.test_root.is_some() && !test_shows_dialogs() {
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
    if paths.test_root.is_some() && !test_shows_dialogs() {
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

/// An isolated run that shows the real dialogs, for a test to answer.
fn test_shows_dialogs() -> bool {
    #[cfg(any(debug_assertions, feature = "perf-trace"))]
    if std::env::var("WISP_INSTALL_TEST_ACTION").as_deref() == Ok("dialog") {
        return true;
    }
    false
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

    #[cfg(any(debug_assertions, feature = "perf-trace"))]
    #[test]
    fn start_with_windows_follows_a_copy_that_moved() {
        struct Key(HSTRING);
        impl Drop for Key {
            fn drop(&mut self) {
                let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &self.0) };
            }
        }
        let dir = tempfile::Builder::new()
            .prefix("wisp-install-")
            .rand_bytes(12)
            .tempdir()
            .unwrap();
        let _key = Key(HSTRING::from(format!(
            r"Software\WispInstallTest-{}",
            dir.path().file_name().unwrap().to_str().unwrap()
        )));
        let paths = Locations::isolated(dir.path().into()).unwrap();
        let [old, here] = ["old.exe", "Wisp portable.exe"].map(|name| dir.path().join(name));
        let quoted = |path: &Path| format!("\"{}\"", path.display());
        fs::write(&here, []).unwrap();

        // Off stays off.
        paths.repair_startup(&here).unwrap();
        assert_eq!(paths.run_command().unwrap(), None);

        // Another copy that still exists keeps starting.
        fs::write(&old, []).unwrap();
        paths.set_run_command(&quoted(&old)).unwrap();
        paths.repair_startup(&here).unwrap();
        assert_eq!(paths.run_command().unwrap(), Some(quoted(&old)));

        fs::remove_file(&old).unwrap();
        paths.repair_startup(&here).unwrap();
        assert_eq!(paths.run_command().unwrap(), Some(quoted(&here)));

        let custom = format!("{} --show", quoted(&old));
        paths.set_run_command(&custom).unwrap();
        paths.repair_startup(&here).unwrap();
        assert_eq!(paths.run_command().unwrap(), Some(custom));
    }

    /// Every input there is, checked against the rules the flow promises.
    #[test]
    fn every_launch_keeps_the_promises() {
        let own = [0, 10, 1, 0];
        let installs = [
            Installed::Here,
            Installed::Missing,
            Installed::Elsewhere(None),
            Installed::Elsewhere(Some([0, 9, 99, 99])),
            Installed::Elsewhere(Some(own)),
            Installed::Elsewhere(Some([0, 10, 1, 1])),
        ];
        let mut checked = 0;
        for intent in [Intent::Start, Intent::Open, Intent::Install, Intent::Uninstall] {
            for installed in installs {
                for (registered, portable, own_version) in [false, true]
                    .into_iter()
                    .flat_map(|r| [false, true].map(move |p| (r, p)))
                    .flat_map(|(r, p)| [None, Some(own)].map(move |v| (r, p, v)))
                {
                    let state = State {
                        installed,
                        registered,
                        own_version,
                        portable,
                    };
                    let launch = decide(intent, state);
                    let why = format!("{intent:?} {state:?} -> {launch:?}");
                    let newer = match installed {
                        Installed::Elsewhere(v) => own_version.is_some_and(|own| v.is_none_or(|v| own > v)),
                        _ => false,
                    };
                    // Uninstall acts only from the installed copy, and only when asked.
                    assert_eq!(
                        launch == Launch::Uninstall,
                        intent == Intent::Uninstall && installed == Installed::Here,
                        "{why}"
                    );
                    if intent == Intent::Uninstall {
                        assert!(matches!(launch, Launch::Uninstall | Launch::IgnoreUninstall), "{why}");
                        continue;
                    }
                    // The installed copy always runs as itself.
                    if installed == Installed::Here {
                        let expected = if registered { Launch::Run } else { Launch::Repair };
                        assert_eq!(launch, expected, "{why}");
                        continue;
                    }
                    // Arguments never install, replace, ask or hand over.
                    if intent == Intent::Open {
                        assert_eq!(launch, Launch::Run, "{why}");
                        continue;
                    }
                    // An installed copy is only ever replaced by a newer one, never downgraded.
                    assert_eq!(launch == Launch::Replace, newer, "{why}");
                    // Another copy otherwise hands over to the installed one.
                    if matches!(installed, Installed::Elsewhere(_)) && !newer {
                        assert_eq!(launch, Launch::OpenInstalled, "{why}");
                    }
                    // Nothing is installed fresh unless the person asked for it.
                    assert_eq!(
                        launch == Launch::Install,
                        intent == Intent::Install && installed == Installed::Missing,
                        "{why}"
                    );
                    // The question comes only for a plain start, nothing installed, not kept portable.
                    assert_eq!(
                        launch == Launch::OfferInstall,
                        intent == Intent::Start && installed == Installed::Missing && !portable,
                        "{why}"
                    );
                    // A copy kept portable runs as it is while nothing is installed.
                    if intent == Intent::Start && installed == Installed::Missing && portable {
                        assert_eq!(launch, Launch::Run, "{why}");
                    }
                    checked += 1;
                }
            }
        }
        // 4 intents x 6 install states x 8 combinations, minus those settled early.
        assert_eq!(checked, 3 * 5 * 8 - 5 * 8);
    }

    #[test]
    fn launch_decision() {
        use Intent::*;
        let own = Some([0, 10, 1, 0]);
        let older = Installed::Elsewhere(Some([0, 9, 99, 99]));
        let same = Installed::Elsewhere(own);
        let newer = Installed::Elsewhere(Some([0, 10, 1, 1]));
        let unknown = Installed::Elsewhere(None);
        let missing = Installed::Missing;
        let here = Installed::Here;
        for (intent, installed, registered, portable, expected) in [
            // Uninstall belongs to the installed copy.
            (Uninstall, here, true, false, Launch::Uninstall),
            (Uninstall, missing, false, true, Launch::IgnoreUninstall),
            (Uninstall, same, false, false, Launch::IgnoreUninstall),
            // The installed copy runs, whatever started it.
            (Start, here, true, false, Launch::Run),
            (Install, here, true, false, Launch::Run),
            (Open, here, false, false, Launch::Repair),
            // Arguments never install or hand over.
            (Open, missing, false, false, Launch::Run),
            (Open, older, false, false, Launch::Run),
            // Another copy hands over to the installed one, updating it if newer.
            (Start, older, false, false, Launch::Replace),
            (Start, unknown, false, true, Launch::Replace),
            (Install, older, false, false, Launch::Replace),
            (Start, same, false, true, Launch::OpenInstalled),
            (Install, newer, false, false, Launch::OpenInstalled),
            // With nothing installed, only the person decides.
            (Install, missing, false, true, Launch::Install),
            (Start, missing, false, true, Launch::Run),
            (Start, missing, false, false, Launch::OfferInstall),
        ] {
            let state = State {
                installed,
                registered,
                own_version: own,
                portable,
            };
            assert_eq!(decide(intent, state), expected, "{intent:?} {state:?}");
        }
        // A copy with no readable version never replaces anything.
        for installed in [same, unknown] {
            let state = State {
                installed,
                registered: false,
                own_version: None,
                portable: false,
            };
            assert_eq!(decide(Start, state), Launch::OpenInstalled);
        }
    }
}

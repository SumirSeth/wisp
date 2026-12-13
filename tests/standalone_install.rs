//! Every path of the standalone install, run for real against a sandbox: a
//! temporary folder and a registry key of its own.
#![cfg(all(any(debug_assertions, feature = "perf-trace"), not(feature = "nightly")))]

use std::{
    fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::RwLock,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HANDLE},
        System::{Registry::*, Threading::CreateMutexW},
    },
    core::{HSTRING, Owned, PCWSTR, w},
};

struct Sandbox {
    folder: tempfile::TempDir,
    key: String,
    download: PathBuf,
    installed: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let folder = tempfile::Builder::new().prefix("wisp-install-").tempdir().unwrap();
        let id = folder.path().file_name().unwrap().to_str().unwrap();
        let key = format!(r"Software\WispInstallTest-{id}");
        let download = folder.path().join("Wisp download.exe");
        fs::copy(env!("CARGO_BIN_EXE_wisp"), &download).unwrap();
        let installed = folder.path().join(r"installed\wisp.exe");
        Self {
            folder,
            key,
            download,
            installed,
        }
    }

    fn command(&self, exe: &Path, action: &str, args: &[&str]) -> Command {
        let mut command = Command::new(exe);
        command
            .env("WISP_INSTALL_TEST_ROOT", self.folder.path())
            .env("WISP_INSTALL_TEST_ACTION", action)
            .env_remove("WISP_INSTALL_TEST_RUNNING")
            .env_remove("WISP_CAPTURE")
            .env_remove("WISP_PERF_SCENARIO")
            .args(args);
        command
    }

    fn run(&self, exe: &Path, action: &str, args: &[&str]) {
        let _shared = LAUNCHES.read().unwrap_or_else(|e| e.into_inner());
        let output = self.command(exe, action, args).output().unwrap();
        assert!(
            output.status.success(),
            "{exe:?} {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Runs a launch that must end promptly without reporting anything. No
    /// pipes: a helper started by another test could inherit one and hold it open.
    fn run_promptly(&self, exe: &Path, action: &str, args: &[&str]) {
        let _alone = LAUNCHES.write().unwrap_or_else(|e| e.into_inner());
        let run = |args: &[&str]| {
            let started = Instant::now();
            let status = self
                .command(exe, action, args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
            started.elapsed()
        };
        // Windows checks a new file when it first runs. A launch that does
        // nothing takes that delay, and shows how long starting takes right now.
        run(&["--quit"]);
        let idle = run(&["--quit"]);
        let taken = run(args);
        assert!(taken < idle + Duration::from_secs(5), "{exe:?} {args:?}: {taken:?}");
    }

    /// Runs an install that must fail, and returns what it reported.
    fn fail(&self, exe: &Path, action: &str, running: &Path) -> String {
        let output = self
            .command(exe, action, &[])
            .env("WISP_INSTALL_TEST_RUNNING", running)
            .output()
            .unwrap();
        assert!(!output.status.success());
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn shortcut(&self) -> PathBuf {
        self.path(r"Programs\Wisp.lnk")
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.path("launch.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn wait_for_log(&self, expected: &[&str]) {
        wait_for(|| self.log().len() >= expected.len());
        assert_eq!(self.log(), expected);
    }

    fn quoted_install(&self) -> String {
        format!("\"{}\"", self.installed.display())
    }

    fn registered(&self) -> bool {
        self.value("Uninstall", w!("DisplayName")).is_some()
    }

    /// A copy of the download with its own name and file version.
    fn copy(&self, name: &str, version: Option<u32>) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(&self.download, &path).unwrap();
        if let Some(version) = version {
            set_file_version(&path, version);
        }
        path
    }

    /// Holds the lock an install or update takes, as another installer would.
    fn hold_lock(&self) -> Owned<HANDLE> {
        let id = self.folder.path().file_name().unwrap().to_str().unwrap();
        let name = HSTRING::from(format!(r"Local\Wisp.InstallTest.{id}"));
        unsafe { Owned::new(CreateMutexW(None, true, &name).unwrap()) }
    }

    fn settings(&self) -> PathBuf {
        let settings = self.path(r"settings\config.toml");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(&settings, "keep me").unwrap();
        settings
    }

    fn key(&self, subkey: &str) -> HSTRING {
        HSTRING::from(format!(r"{}\{subkey}", self.key))
    }

    fn run_value(&self, path: &Path) {
        let value = HSTRING::from(format!("\"{}\"", path.display()));
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &self.key("Run"),
                w!("Wisp"),
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                ((value.len() + 1) * 2) as u32,
            )
            .ok()
            .unwrap();
        }
    }

    fn value(&self, key: &str, name: PCWSTR) -> Option<String> {
        let mut buffer = [0u16; 1024];
        let mut bytes = size_of_val(&buffer) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &self.key(key),
                name,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if result == ERROR_FILE_NOT_FOUND {
            return None;
        }
        result.ok().unwrap();
        Some(String::from_utf16(&buffer[..(bytes as usize / 2 - 1)]).unwrap())
    }

    fn dword(&self, name: PCWSTR) -> u32 {
        let mut value = 0u32;
        let mut bytes = size_of_val(&value) as u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &self.key("Uninstall"),
                name,
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast()),
                Some(&mut bytes),
            )
            .ok()
            .unwrap();
        }
        value
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(self.key.as_str()));
        }
    }
}

/// Launches that are timed run alone: starting many new programs at once is slow.
static LAUNCHES: RwLock<()> = RwLock::new(());

fn wait_for(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < end, "Installer child process did not finish");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// Change just the fixed file version in a copy of our own build. Both fixtures
// still launch the same isolated executable, while Windows reports different versions.
fn set_file_version(path: &Path, version: u32) {
    let mut image = fs::read(path).unwrap();
    let signature = [0xbd, 0x04, 0xef, 0xfe, 0, 0, 1, 0];
    let mut matches = image
        .windows(signature.len())
        .enumerate()
        .filter(|(_, data)| *data == signature);
    let (offset, _) = matches.next().unwrap();
    assert!(matches.next().is_none());
    image[offset + 8..offset + 12].copy_from_slice(&version.to_le_bytes());
    image[offset + 12..offset + 16].fill(0);
    fs::write(path, image).unwrap();
}

const NEWER: u32 = 999 << 16;

/// Shortcut files hold their target as plain text, in one encoding or both.
fn points_at(shortcut: &Path, target: &Path) -> bool {
    let link = fs::read(shortcut).unwrap().to_ascii_lowercase();
    let target = target.to_str().unwrap().to_ascii_lowercase();
    let wide: Vec<u8> = target.encode_utf16().flat_map(u16::to_le_bytes).collect();
    [target.as_bytes(), &wide[..]]
        .iter()
        .any(|text| link.windows(text.len()).any(|bytes| bytes == *text))
}

#[test]
fn a_new_download_asks_before_it_installs() {
    let test = Sandbox::new();
    let installed_dir = test.installed.parent().unwrap();
    let other = test.path("Another.exe");
    test.run_value(&other);
    test.run(&test.download, "cancel", &[]);
    assert!(!installed_dir.exists() && !test.shortcut().exists() && test.log().is_empty());
    assert_eq!(test.value("Run", w!("Wisp")), Some(format!("\"{}\"", other.display())));
    assert!(!test.registered());

    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    let original = fs::read(&test.download).unwrap();
    assert_eq!(fs::read(&test.installed).unwrap(), original);
    assert!(points_at(&test.shortcut(), &test.installed));
    // No temporary shortcut passes through the Start menu.
    assert_eq!(fs::read_dir(test.path("Programs")).unwrap().count(), 1);
    let quoted = test.quoted_install();
    // A copy elsewhere that started with Windows hands that over to the install.
    assert_eq!(test.value("Run", w!("Wisp")), Some(quoted.clone()));
    for (name, value) in [
        (w!("DisplayName"), "Wisp".into()),
        (w!("DisplayVersion"), env!("CARGO_PKG_VERSION").into()),
        (w!("Publisher"), "Sumir Seth".into()),
        (w!("DisplayIcon"), format!("{quoted},0")),
        (w!("InstallLocation"), installed_dir.display().to_string()),
        (w!("UninstallString"), format!("{quoted} --uninstall")),
        (w!("QuietUninstallString"), format!("{quoted} --uninstall --quiet")),
    ] {
        assert_eq!(test.value("Uninstall", name), Some(value));
    }
    assert_eq!(test.dword(w!("EstimatedSize")), original.len().div_ceil(1024) as u32);
    assert_eq!(test.dword(w!("NoModify")), 1);
    assert_eq!(test.dword(w!("NoRepair")), 1);
    // The download stays where the user saved it.
    assert!(test.download.is_file());
    // Flags that never install do nothing here either.
    test.run(&test.download, "accept", &["--quit"]);
    assert_eq!(test.log(), ["start"]);
}

#[test]
fn an_install_without_a_startup_entry_adds_none() {
    let test = Sandbox::new();
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    assert!(test.value("Run", w!("Wisp")).is_none());
}

#[test]
fn the_installed_copy_repairs_its_registration_once() {
    let test = Sandbox::new();
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    let shortcut = test.shortcut();

    // A shortcut the user removed stays removed while Windows still lists this version.
    fs::remove_file(&shortcut).unwrap();
    test.run(&test.installed, "cancel", &[]);
    test.wait_for_log(&["start", "start"]);
    assert!(!shortcut.exists());

    // Without the Windows entry, both come back.
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, &test.key("Uninstall")).ok().unwrap();
    }
    test.run(&test.installed, "cancel", &[]);
    assert_eq!(test.value("Uninstall", w!("DisplayName")).as_deref(), Some("Wisp"));
    assert!(points_at(&shortcut, &test.installed));

    // A repair leaves a good shortcut alone and corrects one that opens something else.
    let written = fs::metadata(&shortcut).unwrap().modified().unwrap();
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, &test.key("Uninstall")).ok().unwrap();
    }
    std::thread::sleep(Duration::from_millis(50));
    test.run(&test.installed, "cancel", &[]);
    assert!(test.registered());
    assert_eq!(fs::metadata(&shortcut).unwrap().modified().unwrap(), written);

    let elsewhere = Sandbox::new();
    elsewhere.run(&elsewhere.download, "accept", &[]);
    elsewhere.wait_for_log(&["start"]);
    fs::copy(elsewhere.shortcut(), &shortcut).unwrap();
    assert!(!points_at(&shortcut, &test.installed));
    // An update in place changes the version Windows should list.
    set_file_version(&test.installed, NEWER);
    test.run(&test.installed, "cancel", &[]);
    assert!(points_at(&shortcut, &test.installed) && !points_at(&shortcut, &elsewhere.installed));
    assert_eq!(
        test.value("Uninstall", w!("DisplayVersion")).as_deref(),
        Some("999.0.0")
    );

    // Another install or update in progress never keeps the installed Wisp from opening.
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, &test.key("Uninstall")).ok().unwrap();
    }
    let lock = test.hold_lock();
    test.run_promptly(&test.installed, "cancel", &[]);
    assert!(!test.registered());
    drop(lock);
    assert_eq!(test.log(), ["start"; 6]);
}

#[test]
fn a_download_meets_an_installed_copy() {
    let test = Sandbox::new();
    test.run_value(&test.path("Another.exe"));
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    let original = fs::read(&test.download).unwrap();
    let quoted = test.quoted_install();

    // The same version, or an older one, opens the installed copy to check for updates.
    test.run(&test.download, "cancel", &[]);
    test.wait_for_log(&["start", "check"]);
    let older = test.copy("Older.exe", Some(0));
    test.run(&older, "cancel", &[]);
    test.wait_for_log(&["start", "check", "check"]);
    assert_eq!(fs::read(&test.installed).unwrap(), original);
    assert!(older.is_file() && test.download.is_file());

    // A newer one takes its place without asking, also as the copy that starts with Windows.
    let newer = test.copy("Newer.exe", Some(NEWER));
    test.run_value(&older);
    test.run(&newer, "cancel", &[]);
    test.wait_for_log(&["start", "check", "check", "start"]);
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&newer).unwrap());
    assert_eq!(
        test.value("Uninstall", w!("DisplayVersion")).as_deref(),
        Some("999.0.0")
    );
    assert_eq!(test.value("Run", w!("Wisp")), Some(quoted));
    assert!(newer.is_file());

    // So does any copy with a version, over an installed file that has none.
    fs::remove_file(test.installed.with_extension("exe.old")).unwrap();
    fs::write(&test.installed, "not a program").unwrap();
    test.run(&older, "cancel", &[]);
    test.wait_for_log(&["start", "check", "check", "start", "start"]);
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&older).unwrap());
    assert_eq!(test.value("Uninstall", w!("DisplayVersion")).as_deref(), Some("0.0.0"));
}

#[test]
fn an_existing_copy_moves_into_the_install_folder() {
    // Found by its startup entry, right after its own updater swapped it in place.
    let test = Sandbox::new();
    let settings = test.settings();
    let portable = test.copy(r"wisp-portable\wisp.exe", Some(NEWER));
    let folder = portable.parent().unwrap();
    let backup = folder.join("wisp.exe.old");
    fs::copy(&test.download, &backup).unwrap();
    fs::write(folder.join("wisp.exe.new"), "partial download").unwrap();
    test.run_value(&portable);
    let moved = fs::read(&portable).unwrap();
    // "cancel" would decline a dialog; no dialog may be asked.
    test.run(&portable, "cancel", &[]);
    test.wait_for_log(&["start"]);
    assert_eq!(fs::read(&test.installed).unwrap(), moved);
    assert!(points_at(&test.shortcut(), &test.installed));
    assert_eq!(
        test.value("Uninstall", w!("DisplayVersion")).as_deref(),
        Some("999.0.0")
    );
    assert_eq!(test.value("Run", w!("Wisp")), Some(test.quoted_install()));
    // The old copy, its backups and the folder made for it are gone.
    wait_for(|| !folder.exists());
    assert_eq!(fs::read_to_string(&settings).unwrap(), "keep me");
    assert!(test.download.is_file());

    // Found by its startup entry alone, in a folder that holds other things.
    let test = Sandbox::new();
    let portable = test.copy(r"Tools\My Wisp.exe", None);
    let folder = portable.parent().unwrap();
    let backup = folder.join("My Wisp.exe.old");
    fs::copy(&test.download, &backup).unwrap();
    fs::write(folder.join("notes.txt"), "mine").unwrap();
    test.run_value(&portable);
    // The Wisp that just updated may still be exiting from its backup file.
    const FILE_SHARE_READ: u32 = 1;
    let exiting = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&backup)
        .unwrap();
    // No pipes here: the helper that deletes the old copy would hold them
    // open, and this test has to release the backup while it still retries.
    let status = test
        .command(&portable, "cancel", &[])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    test.wait_for_log(&["start"]);
    assert!(test.installed.is_file() && test.registered());
    assert_eq!(test.value("Run", w!("Wisp")), Some(test.quoted_install()));
    wait_for(|| !portable.exists());
    assert!(backup.exists());
    drop(exiting);
    wait_for(|| !backup.exists());
    assert_eq!(fs::read_to_string(folder.join("notes.txt")).unwrap(), "mine");

    // Found by the backup its own update left, with no startup entry: the
    // move adds none.
    let test = Sandbox::new();
    test.settings();
    let portable = test.copy(r"wisp-portable\wisp.exe", Some(NEWER));
    fs::copy(&test.download, portable.with_extension("exe.old")).unwrap();
    test.run(&portable, "cancel", &[]);
    test.wait_for_log(&["start"]);
    assert!(test.installed.is_file() && test.registered());
    assert!(test.value("Run", w!("Wisp")).is_none());
    wait_for(|| !portable.parent().unwrap().exists());

    // Settings alone outlive an uninstall, and a backup that is not older
    // was not left by an update: both still ask. Cancel opens nothing.
    let test = Sandbox::new();
    test.settings();
    let loose = test.copy(r"Tools\wisp.exe", None);
    fs::copy(&test.download, loose.with_extension("exe.old")).unwrap();
    test.run(&loose, "cancel", &[]);
    assert!(test.log().is_empty());
    assert!(loose.is_file() && !test.installed.exists() && !test.registered());
    // Accepted, it installs without a startup entry and the copy stays.
    test.run(&loose, "accept", &[]);
    test.wait_for_log(&["start"]);
    assert!(test.installed.is_file() && test.registered());
    assert!(test.value("Run", w!("Wisp")).is_none());
    assert!(loose.is_file());
}

#[test]
fn a_copy_used_without_installing_is_not_asked_again() {
    let test = Sandbox::new();
    let portable = test.copy(r"USB\wisp.exe", None);
    test.run(&portable, "portable", &[]);
    assert_eq!(test.log(), ["start"]);
    assert!(!test.installed.exists() && !test.registered());
    // Not again, not when it starts with Windows, and not after an update.
    test.run(&portable, "cancel", &[]);
    test.run_value(&portable);
    test.run(&portable, "cancel", &[]);
    fs::copy(&test.download, portable.with_extension("exe.old")).unwrap();
    set_file_version(&portable, NEWER);
    test.run(&portable, "cancel", &[]);
    assert_eq!(test.log(), ["start"; 4]);
    assert!(portable.is_file() && !test.installed.exists());
    assert_eq!(
        test.value("Run", w!("Wisp")),
        Some(format!("\"{}\"", portable.display()))
    );
    // Another copy still asks.
    let other = test.copy(r"Downloads\wisp.exe", None);
    test.run(&other, "cancel", &[]);
    assert_eq!(test.log(), ["start"; 4]);

    // Once Wisp is installed, the installed copy takes over: this newer
    // copy updates it, and one that is not newer asks it to check.
    test.run(&other, "accept", &[]);
    test.wait_for_log(&["start"; 5]);
    test.run(&portable, "cancel", &[]);
    test.wait_for_log(&["start"; 6]);
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&portable).unwrap());
    test.run(&other, "cancel", &[]);
    test.wait_for_log(&["start", "start", "start", "start", "start", "start", "check"]);
}

#[test]
fn a_copy_opened_with_arguments_never_asks() {
    let test = Sandbox::new();
    let loose = test.copy(r"Tools\wisp.exe", None);
    test.run(&loose, "cancel", &["--settings"]);
    assert_eq!(test.log(), ["start"]);
    assert!(!test.installed.exists());
}

#[test]
fn a_move_that_fails_leaves_the_existing_copy_running() {
    let test = Sandbox::new();
    test.settings();
    let portable = test.copy(r"wisp-portable\wisp.exe", None);
    test.run_value(&portable);
    // The Start menu cannot take a shortcut.
    fs::write(test.path("Programs"), "").unwrap();
    let output = test
        .command(&portable, "cancel", &[])
        .env("WISP_INSTALL_TEST_RUNNING", test.path("Running.exe"))
        .output()
        .unwrap();
    assert!(output.status.success());
    // It opens from where it is, so the copy that made way is not started beside it.
    assert_eq!(test.log(), ["fallback"]);
    assert!(portable.is_file());
    assert!(!test.installed.parent().unwrap().exists() && !test.registered());
    assert_eq!(
        test.value("Run", w!("Wisp")),
        Some(format!("\"{}\"", portable.display()))
    );

    // While another install or update runs, it opens from where it is too.
    fs::remove_file(test.path("Programs")).unwrap();
    let lock = test.hold_lock();
    test.run_promptly(&portable, "cancel", &[]);
    drop(lock);
    assert_eq!(test.log(), ["fallback", "start"]);
    assert!(portable.is_file() && !test.installed.exists());

    // Opened with arguments by the Wisp running from here, it stays put.
    test.run(&portable, "cancel", &["--settings"]);
    assert_eq!(test.log(), ["fallback", "start", "start"]);
    assert!(portable.is_file() && !test.installed.exists());

    // The next plain start moves it.
    test.run(&portable, "cancel", &[]);
    test.wait_for_log(&["fallback", "start", "start", "start"]);
    assert!(test.installed.is_file());
    wait_for(|| !portable.parent().unwrap().exists());
}

#[test]
fn a_failed_install_restores_what_was_there() {
    let test = Sandbox::new();
    let running = test.path("Running.exe");
    test.run_value(&running);
    fs::write(test.path("Programs"), "").unwrap();
    let error = test.fail(&test.download, "accept", &running);
    assert!(error.contains("Cannot create the Start menu shortcut"), "{error}");
    // The Wisp that quit for the install is started again.
    assert_eq!(test.log(), [format!("restart {}", running.display())]);
    assert!(!test.installed.parent().unwrap().exists() && !test.registered());
    assert_eq!(
        test.value("Run", w!("Wisp")),
        Some(format!("\"{}\"", running.display()))
    );

    // A failed replacement puts the installed version back.
    fs::remove_file(test.path("Programs")).unwrap();
    fs::remove_file(test.path("launch.log")).unwrap();
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    let original = fs::read(&test.installed).unwrap();
    fs::remove_dir_all(test.path("Programs")).unwrap();
    fs::write(test.path("Programs"), "").unwrap();
    let newer = test.copy("Newer.exe", Some(NEWER));
    let error = test.fail(&newer, "cancel", &test.installed);
    assert!(error.contains("Cannot create the Start menu shortcut"), "{error}");
    assert_eq!(fs::read(&test.installed).unwrap(), original);
    assert!(!test.installed.with_extension("exe.old").exists());
    assert!(!test.installed.with_extension("exe.new").exists());
    assert_eq!(
        test.log(),
        ["start".to_owned(), format!("restart {}", test.installed.display())]
    );
}

#[test]
fn a_second_installer_exits_quietly() {
    // Another installer holds the lock: nothing happens, and promptly.
    let test = Sandbox::new();
    let lock = test.hold_lock();
    test.run_promptly(&test.download, "accept", &[]);
    assert!(!test.installed.parent().unwrap().exists() && !test.registered() && test.log().is_empty());
    drop(lock);

    // Two launches at once end in one install.
    let mut first = test.command(&test.download, "accept", &[]).spawn().unwrap();
    let mut second = test.command(&test.download, "accept", &[]).spawn().unwrap();
    assert!(first.wait().unwrap().success() && second.wait().unwrap().success());
    wait_for(|| !test.log().is_empty());
    std::thread::sleep(Duration::from_secs(1));
    let log = test.log();
    // The second one finds Wisp installed and only asks it to check for updates.
    assert!(
        log == ["start"] || log == ["start", "check"] || log == ["check", "start"],
        "{log:?}"
    );
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&test.download).unwrap());
    assert!(test.registered());
    assert!(!test.installed.with_extension("exe.old").exists());

    // An uninstall waits its turn the same way.
    let lock = test.hold_lock();
    test.run_promptly(&test.installed, "accept", &["--uninstall"]);
    assert!(test.installed.is_file() && test.registered() && test.shortcut().is_file());
    drop(lock);
}

#[test]
fn uninstall_removes_only_what_the_install_added() {
    let test = Sandbox::new();
    let installed_dir = test.installed.parent().unwrap();
    let settings = test.settings();
    fs::remove_file(&settings).unwrap();
    test.run_value(&test.path("Another.exe"));
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    fs::write(&settings, "keep me").unwrap();

    test.run(&test.installed, "cancel", &["--uninstall"]);
    assert!(test.installed.is_file() && test.shortcut().is_file() && test.registered());
    // `--quiet` never removes settings. Leftovers of an earlier attempt go too.
    let stale = installed_dir.join("wisp-uninstall-4294000.exe");
    fs::write(&stale, "left behind").unwrap();
    fs::copy(&test.download, test.installed.with_extension("exe.old")).unwrap();
    test.run(&test.installed, "remove-settings", &["--uninstall", "--quiet"]);
    wait_for(|| !installed_dir.exists());
    assert!(!test.shortcut().exists() && !test.registered());
    assert!(test.value("Run", w!("Wisp")).is_none());
    assert_eq!(fs::read_to_string(&settings).unwrap(), "keep me");

    // With settings kept, the next download still asks.
    // Another copy that starts with Windows keeps doing so after an uninstall.
    let other = test.path("Another.exe");
    let stale = installed_dir.join("wisp-uninstall-4294001.exe");
    fs::create_dir(installed_dir).unwrap();
    fs::write(&stale, "left behind").unwrap();
    let copy = test.copy("Copy.exe", None);
    test.run(&copy, "cancel", &[]);
    assert_eq!(test.log(), ["start"]);
    assert!(!test.registered());
    test.run(&copy, "accept", &[]);
    test.wait_for_log(&["start", "start"]);
    assert!(copy.is_file());
    assert!(!stale.exists());
    test.run_value(&other);
    test.run(&test.installed, "remove-settings", &["--uninstall"]);
    wait_for(|| !installed_dir.exists());
    assert!(!settings.parent().unwrap().exists());
    assert!(!test.shortcut().exists() && !test.registered());
    assert_eq!(test.value("Run", w!("Wisp")), Some(format!("\"{}\"", other.display())));

    // Files the user put in the folder stay, and so does the folder.
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start", "start", "start"]);
    assert_eq!(test.value("Run", w!("Wisp")), Some(test.quoted_install()));
    fs::write(installed_dir.join("notes.txt"), "mine").unwrap();
    // A Start menu shortcut of the same name that opens another program stays as well.
    let elsewhere = Sandbox::new();
    elsewhere.run(&elsewhere.download, "accept", &[]);
    elsewhere.wait_for_log(&["start"]);
    fs::copy(elsewhere.shortcut(), test.shortcut()).unwrap();
    test.run(&test.installed, "accept", &["--uninstall"]);
    wait_for(|| fs::read_dir(installed_dir).unwrap().count() == 1);
    assert!(points_at(&test.shortcut(), &elsewhere.installed) && !test.registered());
    assert_eq!(fs::read_to_string(installed_dir.join("notes.txt")).unwrap(), "mine");
    assert!(test.value("Run", w!("Wisp")).is_none());

    // Uninstall belongs to the installed copy.
    let output = test
        .command(&test.download, "accept", &["--uninstall"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn a_package_manager_copy_is_left_alone() {
    let test = Sandbox::new();
    let local = test.path("Local");
    let package = test.copy(r"Local\Microsoft\WinGet\Packages\SumirSeth.Wisp\wisp.exe", None);
    test.settings();
    let run = |exe: &Path| {
        let output = test
            .command(exe, "accept", &[])
            .env("LOCALAPPDATA", &local)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!test.installed.exists() && !test.registered() && test.log().is_empty());
        assert!(package.is_file());
    };
    run(&package);
    // Reached through a link from outside the package folder, as winget's own links are.
    let junction = test.path("Linked");
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&junction, package.parent().unwrap()])
        .output()
        .unwrap();
    assert!(made.status.success());
    run(&junction.join("wisp.exe"));
    fs::remove_dir(&junction).unwrap();
    // winget starts it through a symlink. Creating one needs Developer Mode or elevation.
    let link = test.path(r"Local\Microsoft\WinGet\Links\wisp.exe");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    match std::os::windows::fs::symlink_file(&package, &link) {
        Ok(()) => run(&link),
        Err(error) => eprintln!("winget symlink not tested: {error}"),
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetErrorMode(mode: u32) -> u32;
}

#[test]
fn a_file_beside_the_download_is_not_loaded_as_a_system_dll() {
    // Should Windows try the planted file after all, the launch fails
    // without putting an error dialog on the screen.
    const SEM_FAILCRITICALERRORS: u32 = 1;
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS);
    }
    let test = Sandbox::new();
    let download = test.copy(r"Downloads\Wisp.exe", None);
    let folder = download.parent().unwrap();
    // Wisp imports both by name, and Windows has no fixed location for either.
    for name in ["version.dll", "dwmapi.dll"] {
        fs::write(folder.join(name), "not a library").unwrap();
    }
    let output = test
        .command(&download, "accept", &[])
        .current_dir(folder)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.status);
    test.wait_for_log(&["start"]);
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&download).unwrap());
}

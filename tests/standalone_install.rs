//! Every path of the standalone install, run for real against a sandbox: a
//! temporary folder and a registry key of its own.
#![cfg(all(any(debug_assertions, feature = "perf-trace"), not(feature = "nightly")))]

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::RwLock,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HANDLE, HWND, LPARAM, LRESULT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, Registry::*, Threading::CreateMutexW},
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, HSTRING, Owned, PCWSTR, w},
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
    // Cancel opens Wisp this once and installs nothing.
    test.run(&test.download, "cancel", &[]);
    assert_eq!(test.log(), ["start"]);
    assert!(!installed_dir.exists() && !test.shortcut().exists());
    fs::remove_file(test.path("launch.log")).unwrap();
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
fn another_account_never_installs_for_that_account() {
    let test = Sandbox::new();
    let other = |args: &[&str]| {
        test.command(&test.download, "accept", args)
            .env("WISP_INSTALL_TEST_OTHER_USER", "1")
            .output()
            .unwrap()
    };
    // A plain start explains, then opens Wisp without installing.
    let output = other(&[]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("another account"));
    assert_eq!(test.log(), ["start"]);
    assert!(!test.installed.exists() && !test.registered() && !test.shortcut().exists());

    // An explicit install refuses and changes nothing.
    let output = other(&["--install"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("another account"));
    assert_eq!(test.log(), ["start"]);
    assert!(!test.installed.exists() && !test.registered());

    // Cancel or closing the notice opens nothing.
    let output = test
        .command(&test.download, "cancel", &[])
        .env("WISP_INSTALL_TEST_OTHER_USER", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(test.log(), ["start"]);

    // A newer copy does not replace the install of the account it was opened from either.
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start", "start"]);
    let installed = fs::read(&test.installed).unwrap();
    let newer = test.copy("Newer.exe", Some(NEWER));
    let output = test
        .command(&newer, "cancel", &[])
        .env("WISP_INSTALL_TEST_OTHER_USER", "1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read(&test.installed).unwrap(), installed);
}

#[test]
fn a_new_install_enables_startup_once() {
    let test = Sandbox::new();
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    assert_eq!(test.value("Run", w!("Wisp")), Some(test.quoted_install()));

    unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, &test.key("Run"), w!("Wisp"))
            .ok()
            .unwrap();
    }
    test.run(&test.installed, "accept", &[]);
    test.wait_for_log(&["start", "start"]);
    assert!(test.value("Run", w!("Wisp")).is_none());

    let newer = test.copy("Newer.exe", Some(NEWER));
    test.run(&newer, "cancel", &[]);
    test.wait_for_log(&["start", "start", "start"]);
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
    // A copy started from the previous version may still be exiting.
    wait_for(|| fs::remove_file(test.installed.with_extension("exe.old")).is_ok());
    fs::write(&test.installed, "not a program").unwrap();
    test.run(&older, "cancel", &[]);
    test.wait_for_log(&["start", "check", "check", "start", "start"]);
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&older).unwrap());
    assert_eq!(test.value("Uninstall", w!("DisplayVersion")).as_deref(), Some("0.0.0"));
}

#[test]
fn an_existing_copy_asks_like_any_other() {
    // A startup entry, the backup an update leaves, or settings: none of them
    // install without asking, and declining changes nothing.
    for (run, backup) in [(true, false), (false, true), (true, true)] {
        let test = Sandbox::new();
        let settings = test.settings();
        let loose = test.copy(r"wisp-portable\wisp.exe", Some(NEWER));
        if backup {
            fs::copy(&test.download, loose.with_extension("exe.old")).unwrap();
        }
        if run {
            test.run_value(&loose);
        }
        test.run(&loose, "cancel", &[]);
        assert_eq!(test.log(), ["start"]);
        assert!(!test.installed.exists() && !test.registered());
        fs::remove_file(test.path("launch.log")).unwrap();

        // Accepted, it installs; the copy, its folder and the settings stay.
        let original = fs::read(&loose).unwrap();
        test.run(&loose, "accept", &[]);
        test.wait_for_log(&["start"]);
        assert_eq!(fs::read(&test.installed).unwrap(), original);
        assert!(test.registered() && points_at(&test.shortcut(), &test.installed));
        assert_eq!(fs::read(&loose).unwrap(), original);
        assert_eq!(fs::read_to_string(&settings).unwrap(), "keep me");
        // A copy that started with Windows hands that over; none is added otherwise.
        let expected = run.then(|| test.quoted_install());
        assert_eq!(test.value("Run", w!("Wisp")), expected, "run {run}, backup {backup}");

        // From then on, that copy opens the installed one.
        test.run(&loose, "cancel", &[]);
        test.wait_for_log(&["start", "check"]);
    }
}

#[test]
fn a_copy_used_without_installing_is_not_asked_again() {
    let test = Sandbox::new();
    let portable = test.copy(r"USB\wisp.exe", None);
    test.run(&portable, "portable", &[]);
    assert_eq!(test.log(), ["start"]);
    assert!(!test.installed.exists() && !test.registered());
    assert!(test.value("Run", w!("Wisp")).is_none());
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
    // Another copy still asks; cancelled, it opens once and is not remembered.
    let other = test.copy(r"Downloads\wisp.exe", None);
    test.run(&other, "cancel", &[]);
    assert_eq!(test.log(), ["start"; 5]);
    assert_eq!(test.portable_list().trim(), portable.display().to_string());

    // Once Wisp is installed, the installed copy takes over: this newer
    // copy updates it, and one that is not newer asks it to check.
    test.run(&other, "accept", &[]);
    test.wait_for_log(&["start"; 6]);
    test.run(&portable, "cancel", &[]);
    test.wait_for_log(&["start"; 7]);
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&portable).unwrap());
    test.run(&other, "cancel", &[]);
    test.wait_for_log(&["start", "start", "start", "start", "start", "start", "start", "check"]);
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
fn settings_installs_a_portable_copy() {
    let test = Sandbox::new();
    let portable = test.copy(r"USB\wisp.exe", None);
    test.run_value(&portable);
    test.run(&portable, "portable", &[]);
    assert_eq!(test.log(), ["start"]);

    // Another install holds the lock: Settings says so, and nothing changes.
    let lock = test.hold_lock();
    let output = test.command(&portable, "cancel", &["--install"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Try again"));
    drop(lock);
    assert!(!test.installed.exists());

    // The button installs without asking; the running copy makes way.
    let output = test
        .command(&portable, "cancel", &["--install"])
        .env("WISP_INSTALL_TEST_RUNNING", &portable)
        .output()
        .unwrap();
    assert!(output.status.success());
    test.wait_for_log(&["start", "start"]);
    assert!(test.registered() && points_at(&test.shortcut(), &test.installed));
    assert_eq!(test.value("Run", w!("Wisp")), Some(test.quoted_install()));
    assert!(portable.is_file());
    // The portable copy now opens the installed one.
    test.run(&portable, "cancel", &[]);
    test.wait_for_log(&["start", "start", "check"]);
}

#[test]
fn a_failed_install_restores_what_was_there() {
    let test = Sandbox::new();
    let running = test.path("Running.exe");
    test.run_value(&running);
    fs::write(test.path("Programs"), "").unwrap();
    // Install was chosen in the question, so the error is shown and Wisp still opens.
    let output = test
        .command(&test.download, "accept", &[])
        .env("WISP_INSTALL_TEST_RUNNING", &running)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
    assert!(error.contains("Cannot create the Start menu shortcut"), "{error}");
    // The Wisp that quit for the install is started again.
    assert_eq!(
        test.log(),
        [format!("restart {}", running.display()), "start".to_owned()]
    );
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
    test.run_value(&running);
    let error = test.fail(&newer, "cancel", &test.installed);
    assert!(error.contains("Cannot create the Start menu shortcut"), "{error}");
    assert_eq!(fs::read(&test.installed).unwrap(), original);
    assert!(!test.installed.with_extension("exe.old").exists());
    assert!(!test.installed.with_extension("exe.new").exists());
    // So does the startup entry the replacement had moved.
    assert_eq!(
        test.value("Run", w!("Wisp")),
        Some(format!("\"{}\"", running.display()))
    );
    assert_eq!(
        test.log(),
        ["start".to_owned(), format!("restart {}", test.installed.display())]
    );
}

#[test]
fn a_second_installer_exits_quietly() {
    // Another installer holds the lock: nothing is installed, and Wisp
    // still opens promptly for someone who chose Install.
    let test = Sandbox::new();
    let lock = test.hold_lock();
    test.run_promptly(&test.download, "accept", &[]);
    assert!(!test.installed.parent().unwrap().exists() && !test.registered());
    assert_eq!(test.log(), ["start"]);
    fs::remove_file(test.path("launch.log")).unwrap();
    drop(lock);

    // Two launches at once end in one install.
    let mut first = test.command(&test.download, "accept", &[]).spawn().unwrap();
    let mut second = test.command(&test.download, "accept", &[]).spawn().unwrap();
    assert!(first.wait().unwrap().success() && second.wait().unwrap().success());
    wait_for(|| !test.log().is_empty());
    std::thread::sleep(Duration::from_secs(1));
    let log = test.log();
    // The second one finds Wisp installed and only asks it to check for updates.
    // On a slow computer it stops waiting for the first and opens Wisp, as above.
    assert!(
        log == ["start"] || log == ["start", "check"] || log == ["check", "start"] || log == ["start", "start"],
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
    assert_eq!(test.log(), ["start", "start"]);
    assert!(!test.registered());
    test.run(&copy, "accept", &[]);
    test.wait_for_log(&["start", "start", "start"]);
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
    test.wait_for_log(&["start", "start", "start", "start"]);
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

// ---------------------------------------------------------------------------
// Exhaustive matrix: every way Wisp can start, against every install state,
// with and without a copy kept portable, with and without another install
// holding the lock, and every dialog answer. Each case runs the real exe.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setup {
    Missing,
    Here,
    HereUnregistered,
    OlderElsewhere,
    SameElsewhere,
    NewerElsewhere,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Plain,
    WithArguments,
    InstallButton,
    QuietUninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// Opens from where it is; nothing changes.
    Runs,
    /// Opens, after restoring its Apps entry.
    Repairs,
    /// Opens with its Apps entry left alone, because another install is busy.
    RunsUnrepaired,
    /// Remembered as portable, then opens.
    KeptPortable,
    /// This copy becomes the installed one, which then opens.
    Installs,
    /// The installed copy opens instead.
    OpensInstalled,
    Uninstalls,
    /// Exits; nothing changes.
    Nothing,
    /// Exits with an error; nothing changes.
    Refused,
}

/// The flow as the PR describes it, written out on its own.
fn promised(setup: Setup, start: Start, portable: bool, answer: &str, locked: bool) -> Outcome {
    use Outcome::*;
    let installed_here = matches!(setup, Setup::Here | Setup::HereUnregistered);
    let wanted = match start {
        Start::QuietUninstall if installed_here => Uninstalls,
        Start::QuietUninstall => Refused,
        _ if setup == Setup::Here => Runs,
        _ if setup == Setup::HereUnregistered => Repairs,
        Start::WithArguments => Runs,
        _ if setup == Setup::OlderElsewhere => Installs,
        _ if matches!(setup, Setup::SameElsewhere | Setup::NewerElsewhere) => OpensInstalled,
        Start::InstallButton => Installs,
        _ if portable => Runs,
        _ => match answer {
            "accept" => Installs,
            "portable" => KeptPortable,
            // Cancel opens Wisp this once, and remembers nothing.
            _ => Runs,
        },
    };
    if !locked {
        return wanted;
    }
    // Only changes need the lock. Opening never waits for it.
    match wanted {
        Repairs => RunsUnrepaired,
        // Someone who chose Install in the question still gets Wisp.
        Installs if setup == Setup::Missing && start == Start::Plain => Runs,
        Installs | Uninstalls if start == Start::InstallButton => Refused,
        Installs | Uninstalls => Nothing,
        other => other,
    }
}

impl Sandbox {
    fn set_value(&self, key: &str, name: PCWSTR, value: &str) {
        let value = HSTRING::from(value);
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &self.key(key),
                name,
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                ((value.len() + 1) * 2) as u32,
            )
            .ok()
            .unwrap();
        }
    }

    fn portable_list(&self) -> String {
        fs::read_to_string(self.path(r"settings\portable.txt")).unwrap_or_default()
    }

    /// Prepares an install state, and returns the copy to start.
    fn prepare(&self, setup: Setup, portable: bool) -> PathBuf {
        let loose = self.copy(r"Loose\wisp.exe", None);
        match setup {
            Setup::Missing => {}
            Setup::Here | Setup::HereUnregistered => {
                self.run(&self.download, "accept", &[]);
                self.wait_for_log(&["start"]);
                fs::remove_file(self.path("launch.log")).unwrap();
                if setup == Setup::HereUnregistered {
                    self.set_value("Uninstall", w!("DisplayVersion"), "0.0.0");
                }
            }
            Setup::OlderElsewhere | Setup::SameElsewhere | Setup::NewerElsewhere => {
                fs::create_dir_all(self.installed.parent().unwrap()).unwrap();
                fs::copy(&self.download, &self.installed).unwrap();
                // Registered as an install would, so opening it has nothing to repair.
                let version = match setup {
                    Setup::OlderElsewhere => {
                        set_file_version(&self.installed, 0);
                        "0.0.0"
                    }
                    Setup::NewerElsewhere => {
                        set_file_version(&self.installed, NEWER);
                        "999.0.0"
                    }
                    _ => env!("CARGO_PKG_VERSION"),
                };
                self.set_value("Uninstall", w!("DisplayName"), "Wisp");
                self.set_value("Uninstall", w!("DisplayVersion"), version);
            }
        }
        let source = if matches!(setup, Setup::Here | Setup::HereUnregistered) {
            self.installed.clone()
        } else {
            loose
        };
        if portable {
            fs::create_dir_all(self.path("settings")).unwrap();
            fs::write(self.path(r"settings\portable.txt"), format!("{}\n", source.display())).unwrap();
        }
        source
    }
}

fn run_case(setup: Setup, start: Start, portable: bool, answer: &str, locked: bool) {
    let case = format!("{setup:?} {start:?} portable={portable} answer={answer} locked={locked}");
    let test = Sandbox::new();
    let source = test.prepare(setup, portable);
    let source_bytes = fs::read(&source).unwrap();
    let installed_before = fs::read(&test.installed).ok();
    let registered_before = test.registered();
    let portable_before = test.portable_list();
    let args: &[&str] = match start {
        Start::Plain => &[],
        Start::WithArguments => &["--settings"],
        Start::InstallButton => &["--install"],
        Start::QuietUninstall => &["--uninstall", "--quiet"],
    };
    let lock = locked.then(|| test.hold_lock());
    let output = test.command(&source, answer, args).output().unwrap();
    drop(lock);
    let outcome = promised(setup, start, portable, answer, locked);
    assert_eq!(
        output.status.success(),
        outcome != Outcome::Refused,
        "{case}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let unchanged = |test: &Sandbox| {
        assert_eq!(
            fs::read(&test.installed).ok(),
            installed_before,
            "{case}: installed copy"
        );
        assert_eq!(test.registered(), registered_before, "{case}: Apps entry");
        assert_eq!(test.portable_list(), portable_before, "{case}: portable list");
    };
    match outcome {
        Outcome::Runs | Outcome::RunsUnrepaired => {
            assert_eq!(test.log(), ["start"], "{case}");
            unchanged(&test);
        }
        Outcome::Repairs => {
            assert_eq!(test.log(), ["start"], "{case}");
            assert!(test.registered(), "{case}");
        }
        Outcome::KeptPortable => {
            assert_eq!(test.log(), ["start"], "{case}");
            assert!(!test.installed.exists(), "{case}");
            assert_eq!(test.portable_list().trim(), source.display().to_string(), "{case}");
        }
        Outcome::Installs => {
            test.wait_for_log(&["start"]);
            assert_eq!(fs::read(&test.installed).unwrap(), source_bytes, "{case}");
            assert!(
                test.registered() && points_at(&test.shortcut(), &test.installed),
                "{case}"
            );
            assert_eq!(test.portable_list(), portable_before, "{case}: portable list");
        }
        Outcome::OpensInstalled => {
            test.wait_for_log(&["check"]);
            unchanged(&test);
        }
        Outcome::Uninstalls => {
            wait_for(|| !test.installed.exists());
            assert!(!test.registered() && !test.shortcut().exists(), "{case}");
        }
        Outcome::Nothing | Outcome::Refused => {
            std::thread::sleep(Duration::from_millis(300));
            assert!(test.log().is_empty(), "{case}: {:?}", test.log());
            unchanged(&test);
        }
    }
    // No copy is ever moved or deleted, except the installed one by its own uninstall.
    if source != test.installed {
        assert_eq!(fs::read(&source).unwrap(), source_bytes, "{case}: source copy");
    }
    // Settings are never touched.
    assert!(
        !test.path(r"settings\config.toml").exists()
            || fs::read_to_string(test.path(r"settings\config.toml")).unwrap() == "keep me"
    );
}

#[test]
fn every_launch_does_what_the_flow_promises() {
    let setups = [
        Setup::Missing,
        Setup::Here,
        Setup::HereUnregistered,
        Setup::OlderElsewhere,
        Setup::SameElsewhere,
        Setup::NewerElsewhere,
    ];
    let starts = [
        Start::Plain,
        Start::WithArguments,
        Start::InstallButton,
        Start::QuietUninstall,
    ];
    let mut cases = Vec::new();
    for setup in setups {
        for start in starts {
            for portable in [false, true] {
                for locked in [false, true] {
                    let asks = setup == Setup::Missing && start == Start::Plain && !portable;
                    // A wrongly shown question would install with "accept", which the checks catch.
                    let answers: &[&str] = if asks {
                        &["accept", "portable", "cancel"]
                    } else {
                        &["accept"]
                    };
                    for &answer in answers {
                        cases.push((setup, start, portable, answer, locked));
                    }
                }
            }
        }
    }
    assert_eq!(cases.len(), 6 * 4 * 2 * 2 + 2 * 2);
    // Each case has its own folder, registry key and lock, so they run side by side.
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                while let Some(&(setup, start, portable, answer, locked)) =
                    cases.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    run_case(setup, start, portable, answer, locked);
                }
            });
        }
    });
}

// ---------------------------------------------------------------------------
// The real dialogs, answered by posting to the test's own dialog window.

const TDM_CLICK_BUTTON: u32 = WM_USER + 102;
const TDM_CLICK_VERIFICATION: u32 = WM_USER + 113;

fn dialog_of(pid: u32) -> Option<HWND> {
    struct Search(u32, Option<HWND>);
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        let mut class = [0u16; 16];
        let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
        if owner == search.0
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
            && class[..len] == *"#32770".encode_utf16().collect::<Vec<_>>()
        {
            search.1 = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut search = Search(pid, None);
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&raw mut search as isize));
    }
    search.1
}

/// Starts a copy that shows its real dialog, answers it, and waits for the copy to exit.
fn answer(test: &Sandbox, exe: &Path, args: &[&str], button: i32, tick: bool) {
    let mut child = test.command(exe, "dialog", args).spawn().unwrap();
    let mut found = None;
    wait_for(|| {
        found = dialog_of(child.id());
        found.is_some()
    });
    let hwnd = found.unwrap();
    std::thread::sleep(Duration::from_millis(200));
    unsafe {
        if tick {
            PostMessageW(Some(hwnd), TDM_CLICK_VERIFICATION, WPARAM(1), LPARAM(0)).unwrap();
        }
        PostMessageW(Some(hwnd), TDM_CLICK_BUTTON, WPARAM(button as usize), LPARAM(0)).unwrap();
    }
    assert!(child.wait().unwrap().success());
}

#[test]
fn the_real_install_dialog_does_what_each_button_says() {
    // Cancel, the close button and Esc: Wisp opens this once; nothing is installed or remembered.
    let test = Sandbox::new();
    let loose = test.copy(r"Loose\wisp.exe", None);
    answer(&test, &loose, &[], 2, false);
    assert_eq!(test.log(), ["start"]);
    assert!(!test.installed.exists() && test.portable_list().is_empty());
    // Use without installing: remembered, opens, and is not asked again.
    answer(&test, &loose, &[], 101, false);
    assert_eq!(test.log(), ["start", "start"]);
    assert!(!test.installed.exists());
    assert_eq!(test.portable_list().trim(), loose.display().to_string());
    test.run(&loose, "dialog", &[]);
    assert_eq!(test.log(), ["start"; 3]);
    // Install, from another copy.
    let other = test.copy(r"Other\wisp.exe", None);
    answer(&test, &other, &[], 100, false);
    test.wait_for_log(&["start"; 4]);
    assert!(test.registered() && test.installed.is_file());
}

#[test]
fn the_real_uninstall_dialog_does_what_each_button_says() {
    let test = Sandbox::new();
    let settings = test.settings();
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start"]);
    // Cancel keeps everything.
    answer(&test, &test.installed, &["--uninstall"], 2, false);
    assert!(test.installed.is_file() && test.registered());
    // Uninstall keeps settings unless the box is ticked.
    answer(&test, &test.installed, &["--uninstall"], 100, false);
    wait_for(|| !test.installed.exists());
    assert!(!test.registered() && settings.is_file());
    test.run(&test.download, "accept", &[]);
    test.wait_for_log(&["start", "start"]);
    answer(&test, &test.installed, &["--uninstall"], 100, true);
    wait_for(|| !test.installed.exists());
    assert!(!settings.parent().unwrap().exists());
}

// ---------------------------------------------------------------------------
// The real "close the running Wisp" step, against a stand-in Wisp window that
// this test owns. The installer only closes a Wisp that runs from the path it
// is told, so no real Wisp is ever touched.

/// Run as its own process by the test below: a hidden Wisp launcher window
/// that exits when asked to quit, as Wisp does.
#[test]
#[ignore = "helper process for a_running_wisp_is_closed_for_the_install"]
fn stand_in_wisp() {
    if std::env::var_os("WISP_STAND_IN").is_none() {
        return;
    }
    const WM_APP_QUIT: u32 = WM_APP + 4;
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_APP_QUIT {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: w!("Wisp.Launcher"),
            ..Default::default()
        };
        assert!(RegisterClassW(&class) != 0);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("Wisp.Launcher"),
            w!("stand-in"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .unwrap();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

#[test]
fn a_running_wisp_is_closed_for_the_install() {
    // A real Stable Wisp would own the window class; never run beside one.
    if unsafe { FindWindowW(w!("Wisp.Launcher"), None) }.is_ok() {
        panic!("Quit Wisp (Stable) before running this test.");
    }
    let me = std::env::current_exe().unwrap();
    let mut stand_in = Command::new(&me)
        .args(["--exact", "stand_in_wisp", "--ignored", "--quiet"])
        .env("WISP_STAND_IN", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(|| unsafe { FindWindowW(w!("Wisp.Launcher"), None) }.is_ok());

    let test = Sandbox::new();
    let portable = test.copy(r"USB\wisp.exe", None);
    // Told about another path, the installer leaves the window alone.
    let output = test
        .command(&portable, "cancel", &["--install"])
        .env("WISP_INSTALL_TEST_QUIT", test.path("Elsewhere.exe"))
        .output()
        .unwrap();
    assert!(output.status.success());
    test.wait_for_log(&["start"]);
    assert!(
        stand_in.try_wait().unwrap().is_none(),
        "a Wisp from another folder was closed"
    );

    // The Settings button's install closes the Wisp it was started from first.
    let test = Sandbox::new();
    let portable = test.copy(r"USB\wisp.exe", None);
    let output = test
        .command(&portable, "cancel", &["--install"])
        .env("WISP_INSTALL_TEST_QUIT", &me)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(stand_in.wait().unwrap().success());
    test.wait_for_log(&["start"]);
    assert!(test.registered() && test.installed.is_file());
}

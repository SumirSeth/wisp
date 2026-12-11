#![cfg(all(debug_assertions, not(feature = "nightly")))]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use windows::{
    Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*},
    core::{HSTRING, PCWSTR, w},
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

    fn run(&self, exe: &Path, action: &str, args: &[&str]) {
        let output = Command::new(exe)
            .env("WISP_INSTALL_TEST_ROOT", self.folder.path())
            .env("WISP_INSTALL_TEST_ACTION", action)
            .env_remove("WISP_CAPTURE")
            .env_remove("WISP_PERF_SCENARIO")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{exe:?} {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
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

#[test]
fn standalone_lifecycle_uses_only_the_isolated_install() {
    let test = Sandbox::new();
    let dir = test.folder.path();
    let shortcut = dir.join(r"Programs\Wisp.lnk");
    let settings = dir.join(r"settings\config.toml");
    let log = dir.join("launch.log");
    let installed_dir = test.installed.parent().unwrap();
    let other = dir.join("Another.exe");
    test.run_value(&other);
    test.run(&test.download, "cancel", &[]);
    assert!(!installed_dir.exists() && !shortcut.exists() && !log.exists());
    assert_eq!(test.value("Run", w!("Wisp")), Some(format!("\"{}\"", other.display())));
    assert!(test.value("Uninstall", w!("DisplayName")).is_none());

    test.run_value(&test.download);
    test.run(&test.download, "accept", &[]);
    wait_for(|| fs::read_to_string(&log).is_ok_and(|log| log.lines().count() == 1));
    let original = fs::read(&test.download).unwrap();
    assert_eq!(fs::read(&test.installed).unwrap(), original);
    assert!(shortcut.is_file());
    let quoted = format!("\"{}\"", test.installed.display());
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

    fs::remove_file(&shortcut).unwrap();
    test.run(&test.installed, "cancel", &[]);
    assert!(shortcut.is_file());
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, &test.key("Uninstall")).ok().unwrap();
    }
    test.run(&test.installed, "cancel", &[]);
    assert_eq!(test.value("Uninstall", w!("DisplayName")).as_deref(), Some("Wisp"));

    test.run(&test.download, "cancel", &[]);
    wait_for(|| fs::read_to_string(&log).is_ok_and(|log| log.lines().count() == 4));
    assert_eq!(fs::read(&test.installed).unwrap(), original);
    let older = dir.join("Older.exe");
    fs::copy(&test.download, &older).unwrap();
    set_file_version(&older, 0);
    test.run(&older, "cancel", &[]);
    wait_for(|| fs::read_to_string(&log).is_ok_and(|log| log.lines().count() == 5));
    assert_eq!(fs::read(&test.installed).unwrap(), original);
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(),
        ["start", "start", "start", "check", "check"]
    );
    let newer = dir.join("Newer.exe");
    fs::copy(&test.download, &newer).unwrap();
    set_file_version(&newer, 999 << 16);
    test.run(&newer, "cancel", &[]);
    wait_for(|| fs::read_to_string(&log).is_ok_and(|log| log.lines().count() == 6));
    assert_eq!(fs::read(&test.installed).unwrap(), fs::read(&newer).unwrap());
    assert_eq!(
        test.value("Uninstall", w!("DisplayVersion")).as_deref(),
        Some("999.0.0")
    );
    assert_eq!(test.value("Run", w!("Wisp")), Some(quoted));

    fs::create_dir(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "keep me").unwrap();
    test.run(&test.installed, "cancel", &["--uninstall"]);
    assert!(test.installed.is_file() && shortcut.is_file() && settings.is_file());
    test.run(&test.installed, "remove-settings", &["--uninstall", "--quiet"]);
    wait_for(|| !installed_dir.exists());
    assert!(!shortcut.exists());
    assert!(test.value("Uninstall", w!("DisplayName")).is_none());
    assert!(test.value("Run", w!("Wisp")).is_none());
    assert_eq!(fs::read_to_string(&settings).unwrap(), "keep me");

    test.run_value(&other);
    test.run(&test.download, "accept", &[]);
    wait_for(|| fs::read_to_string(&log).is_ok_and(|log| log.lines().count() == 7));
    // A copy elsewhere that started with Windows hands that over to the install.
    assert_eq!(
        test.value("Run", w!("Wisp")),
        Some(format!("\"{}\"", test.installed.display()))
    );
    test.run(&test.installed, "remove-settings", &["--uninstall"]);
    wait_for(|| !installed_dir.exists());
    assert!(!settings.parent().unwrap().exists());
    assert!(!shortcut.exists());
    assert!(test.value("Uninstall", w!("DisplayName")).is_none());
    assert!(test.value("Run", w!("Wisp")).is_none());
}

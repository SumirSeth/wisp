//! Checks GitHub for a newer release and installs it next to this app.
//!
//! An update downloads the single release executable, checks SHA256SUMS.txt, then swaps it
//! in. Windows lets a running .exe be renamed but not overwritten, so each old
//! file moves to `<name>.old` first. The next start deletes those files.

use std::{
    io::Write,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0},
        Networking::WinHttp::*,
        System::Threading::*,
    },
    core::{PCWSTR, w},
};

const LATEST_URL: &str = "https://api.github.com/repos/SumirSeth/wisp/releases/latest";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Release {
    /// The tag, such as `v0.2.3`.
    pub tag: String,
    /// The release page.
    pub page: String,
    assets: Vec<(String, String)>,
}

impl Release {
    /// The version without the leading `v`.
    pub fn version(&self) -> &str {
        self.tag.trim_start_matches('v')
    }

    fn asset_url(&self, name: &str) -> Result<&str, String> {
        self.assets
            .iter()
            .find(|(asset, _)| asset == name)
            .map(|(_, url)| url.as_str())
            .ok_or_else(|| {
                format!(
                    "Release {} has no file named {name}. Download it from {}.",
                    self.tag, self.page
                )
            })
    }
}

/// Returns the latest release if it is newer than this app.
pub fn check() -> Result<Option<Release>, String> {
    // Nightly builds are installed by hand; stable releases would replace them.
    if crate::channel::NIGHTLY {
        return Ok(None);
    }
    // Tests can provide a local release response without contacting GitHub.
    // Only local files: the release it names is what gets installed.
    let body = match std::env::var("WISP_RELEASE_URL")
        .ok()
        .and_then(|url| url.strip_prefix("file://").map(String::from))
    {
        Some(path) => std::fs::read(path).map_err(|error| format!("Cannot check for updates: {error}"))?,
        None => get(LATEST_URL).map_err(|error| format!("Cannot check for updates: {error}"))?,
    };
    let release = parse_release(&body)?;
    Ok(is_newer(release.version(), env!("CARGO_PKG_VERSION")).then_some(release))
}

const DISABLED: i32 = 2;
const METERED: i32 = 3;
const UNAVAILABLE: i32 = 4;

pub enum CheckOutcome {
    Checked(Option<Release>),
    Disabled,
    Failed(&'static str),
}

/// Called on a worker thread. Only the launcher writes the shared notice cache.
pub fn run_helper(manual: bool) -> CheckOutcome {
    let output = std::env::current_exe().and_then(|exe| {
        let mut command = Command::new(exe);
        command.arg("--check-updates").creation_flags(CREATE_NO_WINDOW.0);
        if manual {
            command.arg("--manual");
        }
        command.output()
    });
    let Ok(output) = output else {
        return CheckOutcome::Failed("updater didn't start");
    };
    match output.status.code() {
        Some(0) => match serde_json::from_slice(&output.stdout) {
            Ok(release) => CheckOutcome::Checked(release),
            Err(_) => CheckOutcome::Failed("invalid updater response"),
        },
        Some(DISABLED) => CheckOutcome::Disabled,
        Some(METERED) => CheckOutcome::Failed("metered connection"),
        Some(UNAVAILABLE) => CheckOutcome::Failed("network or GitHub unavailable"),
        _ => CheckOutcome::Failed("updater stopped"),
    }
}

pub fn check_hidden(manual: bool) -> i32 {
    if crate::channel::NIGHTLY || (!manual && !crate::config::Config::load().0.check_for_updates) {
        return DISABLED;
    }
    if !manual && metered() {
        return METERED;
    }
    let Ok(release) = check() else { return UNAVAILABLE };
    let mut out = std::io::stdout().lock();
    match serde_json::to_writer(&mut out, &release).is_ok() && out.flush().is_ok() {
        true => 0,
        false => 1,
    }
}

fn metered() -> bool {
    use windows::Win32::{Networking::NetworkListManager::*, System::Com::*};
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return false;
        }
        let result = (|| {
            let manager: INetworkCostManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
            let mut cost = 0;
            manager.GetCost(&mut cost, std::ptr::null()).ok()?;
            // The cost is a set of flags; only these mean the user pays for data.
            let paid = NLM_CONNECTION_COST_FIXED.0
                | NLM_CONNECTION_COST_VARIABLE.0
                | NLM_CONNECTION_COST_OVERDATALIMIT.0
                | NLM_CONNECTION_COST_ROAMING.0;
            Some(cost & paid as u32 != 0)
        })()
        .unwrap_or(false);
        CoUninitialize();
        result
    }
}

/// Downloads and verifies on the caller's worker thread, then swaps this executable.
/// The worker retains the update mutex until shutdown has released launcher resources.
pub fn install(release: &Release, ready: impl FnOnce(Result<(), String>)) {
    let result = (|| {
        if let Some(manager) = crate::install::current_manager() {
            return Err(manager.instruction().into());
        }
        let lock = UpdateLock::acquire().ok_or("Another update is running. Try again when it is done.")?;
        let target = std::env::current_exe().map_err(|e| format!("Cannot find the Wisp executable: {e}"))?;
        install_files(release, &target, get)?;
        Ok((lock, target))
    })();
    match result {
        Err(error) => ready(Err(error)),
        Ok((_lock, target)) => {
            let (send, recv) = std::sync::mpsc::channel();
            *SHUTDOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(send);
            ready(Ok(()));
            if !EXITING.load(std::sync::atomic::Ordering::Acquire) && recv.recv().is_err() {
                rollback(&target);
                return;
            }
            if let Err(error) = restart(&target) {
                rollback(&target);
                let _ = restart(&target);
                crate::util::error_box(&format!(
                    "Cannot start the update; the previous Wisp was restored: {error}"
                ));
            }
        }
    }
}
static EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SHUTDOWN: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> = std::sync::Mutex::new(None);
static WORKER: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> = std::sync::Mutex::new(None);
pub fn set_worker(worker: std::thread::JoinHandle<()>) {
    *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
}
/// Called after app::run drops hotkeys, windows, COM and the instance mutex.
pub fn finish_restart() {
    EXITING.store(true, std::sync::atomic::Ordering::Release);
    if let Some(send) = SHUTDOWN.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = send.send(());
    }
    if let Some(worker) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = worker.join();
    }
}
/// Starts Wisp in its own folder, not one the previous process happened to be in.
pub(crate) fn restart(target: &Path) -> Result<(), String> {
    let mut command = Command::new(target);
    if let Some(folder) = target.parent().filter(|folder| folder.is_dir()) {
        command.current_dir(folder);
    }
    command.spawn().map(|_| ()).map_err(|e| e.to_string())
}
pub(crate) fn rollback(target: &Path) {
    let old = old_path(target);
    if old.is_file() {
        let _ = std::fs::remove_file(target);
        let _ = std::fs::rename(old, target);
    }
}
fn install_files(
    release: &Release,
    target: &Path,
    mut download: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let name = format!("wisp-{}-x86_64.exe", release.tag);
    // Resolve both assets before downloading anything.
    let url = release.asset_url(&name)?;
    let sums = download(release.asset_url("SHA256SUMS.txt")?)?;
    let sums = String::from_utf8(sums).map_err(|e| e.to_string())?;
    let bytes = download(url)?;
    verify(&name, &bytes, &parse_sums(&sums))?;
    stage_and_swap(target, |file| file.write_all(&bytes))
}

pub(crate) fn stage_and_swap(
    target: &Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), String> {
    let new = with_suffix(target, ".new");
    // Flushed to disk before the swap, so a power cut cannot leave an empty
    // or partial file under Wisp's name.
    let staged = std::fs::File::create(&new).and_then(|mut file| {
        write(&mut file)?;
        file.sync_all()
    });
    if let Err(error) = staged {
        let _ = std::fs::remove_file(&new);
        return Err(format!("Cannot save the update: {error}"));
    }
    if let Err(error) = swap(target, &new) {
        let _ = std::fs::remove_file(new);
        return Err(error);
    }
    Ok(())
}
fn verify(asset: &str, bytes: &[u8], sums: &[(&str, &str)]) -> Result<(), String> {
    let expected = sums
        .iter()
        .find(|(name, _)| *name == asset)
        .map(|(_, hash)| *hash)
        .ok_or_else(|| format!("SHA256SUMS.txt has no checksum for {asset}. Nothing was changed."))?;
    if !sha256_hex(bytes).eq_ignore_ascii_case(expected) {
        return Err(format!("{asset} does not match its checksum. Nothing was changed."));
    }
    Ok(())
}
/// Cleans this executable's backup and the exact legacy update filenames.
pub(crate) fn cleanup(target: &Path) -> bool {
    let Some(dir) = target.parent() else { return false };
    if crate::migration::settings_running(dir) {
        return false;
    }
    std::iter::once(old_path(target))
        .chain(["wisp.exe.old", "wisp-settings.exe", "wisp-settings.exe.old"].map(|name| dir.join(name)))
        .all(|path| {
            // Never follow a directory or symlink into another installation.
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_file() => std::fs::remove_file(path).is_ok(),
                Ok(_) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            }
        })
}
pub fn remove_old_files() {
    if crate::install::current_manager().is_some() {
        return;
    }
    let Ok(target) = std::env::current_exe() else {
        return;
    };
    std::thread::spawn(move || {
        for _ in 0..20 {
            if let Some(_lock) = UpdateLock::acquire()
                && cleanup(&target)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

/// A named mutex held while an update replaces files. Each thread that takes
/// it releases it on the same thread, as Windows requires.
pub(crate) struct UpdateLock(HANDLE);

impl UpdateLock {
    fn acquire() -> Option<Self> {
        Self::acquire_named(Self::NAME, 0)
    }

    pub(crate) const NAME: PCWSTR = w!("Local\\Wisp.Settings.Update");

    pub(crate) fn acquire_named(name: PCWSTR, timeout_ms: u32) -> Option<Self> {
        unsafe {
            let mutex = CreateMutexW(None, false, name).ok()?;
            let wait = WaitForSingleObject(mutex, timeout_ms);
            if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                Some(Self(mutex))
            } else {
                let _ = CloseHandle(mutex);
                None
            }
        }
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn old_path(target: &Path) -> PathBuf {
    with_suffix(target, ".old")
}

fn with_suffix(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn swap(target: &Path, new: &Path) -> Result<(), String> {
    swap_with(target, new, |from, to| std::fs::rename(from, to))
}
fn swap_with(
    target: &Path,
    new: &Path,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    let old = old_path(target);
    match std::fs::remove_file(&old) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Cannot remove the previous backup: {e}")),
    }
    let existed = target.exists();
    if existed {
        rename(target, &old).map_err(|e| format!("Cannot back up Wisp: {e}"))?;
    }
    if let Err(error) = rename(new, target) {
        if existed && let Err(restore) = std::fs::rename(&old, target) {
            return Err(format!(
                "Cannot install Wisp: {error}. The working backup is at {}: {restore}",
                old.display()
            ));
        }
        return Err(format!("Cannot replace Wisp: {error}"));
    }
    Ok(())
}

fn parse_release(body: &[u8]) -> Result<Release, String> {
    let json: serde_json::Value =
        serde_json::from_slice(body).map_err(|error| format!("Cannot read the release from GitHub: {error}"))?;
    let text = |value: &serde_json::Value, key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let tag = text(&json, "tag_name").ok_or("The release from GitHub has no version.")?;
    let page = text(&json, "html_url").unwrap_or_else(|| "https://github.com/SumirSeth/wisp/releases".into());
    let assets = json
        .get("assets")
        .and_then(|assets| assets.as_array())
        .into_iter()
        .flatten()
        .filter_map(|asset| Some((text(asset, "name")?, text(asset, "browser_download_url")?)))
        .collect();
    Ok(Release { tag, page, assets })
}

/// Reads `HASH  name` lines, the format the release workflow writes.
fn parse_sums(text: &str) -> Vec<(&str, &str)> {
    text.lines()
        .filter_map(|line| {
            let (hash, name) = line.trim().split_once(char::is_whitespace)?;
            Some((name.trim().trim_start_matches('*'), hash))
        })
        .collect()
}

/// A release's version: `MAJOR.MINOR.PATCH`, with or without a leading `v`,
/// then an optional pre-release such as `-beta.1` or `-nightly.20261211`.
/// Build metadata after `+` is ignored.
///
/// Ordered as Semantic Versioning orders them: by the three numbers, then a
/// pre-release before its release, then the pre-release's dot-separated
/// parts, where numbers sort by value and before words.
#[derive(Debug, PartialEq, Eq)]
struct Version<'a> {
    numbers: [u64; 3],
    pre_release: Option<&'a str>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum PreReleasePart<'a> {
    Number(u64),
    Word(&'a str),
}

impl<'a> Version<'a> {
    fn parse(text: &'a str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split_once('+').map_or(text, |(version, _build)| version);
        let (numbers, pre_release) = match text.split_once('-') {
            Some((numbers, pre_release)) => (numbers, Some(pre_release)),
            None => (text, None),
        };
        if pre_release.is_some_and(|pre| pre.split('.').any(str::is_empty)) {
            return None;
        }
        let mut numbers = numbers.split('.').map(number);
        let version = Self {
            numbers: [numbers.next()??, numbers.next()??, numbers.next()??],
            pre_release,
        };
        numbers.next().is_none().then_some(version)
    }

    fn pre_release_parts(&self) -> impl Iterator<Item = PreReleasePart<'a>> {
        self.pre_release
            .into_iter()
            .flat_map(|pre| pre.split('.'))
            .map(|part| number(part).map_or(PreReleasePart::Word(part), PreReleasePart::Number))
    }
}

/// Digits only: `str::parse` would also accept a sign.
fn number(text: &str) -> Option<u64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())?
}

impl Ord for Version<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| other.pre_release.is_some().cmp(&self.pre_release.is_some()))
            .then_with(|| self.pre_release_parts().cmp(other.pre_release_parts()))
    }
}

impl PartialOrd for Version<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Whether `latest` is a newer version than `current`. The one rule for the
/// update check, the saved notice and Settings. A version that cannot be read
/// is never newer, and nothing is newer than one.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (Version::parse(latest), Version::parse(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Requests an https URL and returns the body. WinHTTP follows redirects and
/// uses the system proxy settings.
fn get(url: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::read(path).map_err(|e| e.to_string());
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or("Only https downloads are allowed.")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let path = if path.is_empty() { "/" } else { path };
    let (host, path) = (wide(host), wide(path));
    let fail = |step: &str| format!("{step} failed: {}", windows::core::Error::from_thread().message());

    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    unsafe {
        let agent = wide(format!("Wisp/{}", env!("CARGO_PKG_VERSION")));
        let session = Handle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(fail("Opening a connection"));
        }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000).map_err(|e| e.to_string())?;
        let connection = Handle(WinHttpConnect(
            session.0,
            PCWSTR(host.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if connection.0.is_null() {
            return Err(fail("Connecting"));
        }
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(fail("Creating the request"));
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json, application/octet-stream\r\n"
            .encode_utf16()
            .collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)
            .and_then(|()| WinHttpReceiveResponse(request.0, std::ptr::null_mut()))
            .map_err(|error| format!("The download failed: {}", error.message()))?;

        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|error| error.message())?;
        if status != 200 {
            return Err(format!("GitHub returned HTTP {status}."));
        }

        let mut body = Vec::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read)
                .map_err(|error| format!("The download failed: {}", error.message()))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(body)
    }
}

fn wide(value: impl AsRef<str>) -> Vec<u16> {
    value.as_ref().encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number_not_by_text() {
        for (latest, current) in [
            ("0.10.0", "0.9.9"),
            ("0.10.1", "0.10.0"),
            ("1.0.0", "0.99.99"),
            ("v0.10.2", "0.10.1"),
            ("0.10.2", "v0.10.1"),
            (" 0.10.2\n", "0.10.1"),
        ] {
            assert!(is_newer(latest, current), "{latest} > {current}");
            assert!(!is_newer(current, latest), "{current} < {latest}");
        }
        for same in ["0.10.1", "v0.10.1", "0.10.1+build.7"] {
            assert!(!is_newer(same, "0.10.1"), "{same}");
            assert!(!is_newer("0.10.1", same), "{same}");
        }
    }

    #[test]
    fn a_pre_release_or_nightly_comes_before_its_release() {
        // Each version is older than the next.
        let ascending = [
            "0.10.0",
            "0.10.1-alpha",
            "0.10.1-alpha.1",
            "0.10.1-beta",
            "0.10.1-beta.2",
            "0.10.1-beta.10",
            "0.10.1-nightly.20261210",
            "0.10.1-nightly.20261211",
            "0.10.1-rc.1",
            "0.10.1",
            "0.10.2-nightly.1",
            "0.10.2",
        ];
        for (i, older) in ascending.iter().enumerate() {
            assert!(!is_newer(older, older), "{older}");
            for newer in &ascending[i + 1..] {
                assert!(is_newer(newer, older), "{newer} > {older}");
                assert!(!is_newer(older, newer), "{older} < {newer}");
            }
        }
        // Build metadata never makes a version newer.
        assert!(!is_newer("0.10.1-beta+2", "0.10.1-beta+1"));
    }

    #[test]
    fn a_version_that_cannot_be_read_is_never_newer() {
        for bad in [
            "",
            "oops",
            "0.99",
            "1",
            "1.2.3.4",
            "1.2.x",
            "1..3",
            "+1.2.3",
            "1.-2.3",
            "1.2.3-",
            "1.2.3-a..b",
            "-1.2.3",
        ] {
            assert!(!is_newer(bad, "0.0.1"), "{bad}");
            assert!(!is_newer("99.0.0", bad), "{bad}");
        }
    }

    fn release() -> Release {
        parse_release(br#"{"tag_name":"v0.9.1","assets":[{"name":"wisp-v0.9.1-x86_64.exe","browser_download_url":"exe"},{"name":"SHA256SUMS.txt","browser_download_url":"sums"}]}"#).unwrap()
    }
    #[test]
    fn single_executable_assets_and_checksums_are_required_before_staging() {
        for missing in ["exe", "sums", ""] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("wisp.exe"), b"old").unwrap();
            let mut release = release();
            release.assets.retain(|(_, url)| url != missing);
            let result = install_files(&release, &dir.path().join("wisp.exe"), |url| {
                Ok(if url == "sums" {
                    b"wrong  wisp-v0.9.1-x86_64.exe".to_vec()
                } else {
                    b"new".to_vec()
                })
            });
            assert!(result.is_err());
            assert_eq!(std::fs::read(dir.path().join("wisp.exe")).unwrap(), b"old");
            assert!(!dir.path().join("wisp.exe.new").exists());
            assert!(!dir.path().join("wisp.exe.old").exists());
        }
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(verify("file", b"abc", &[("file", &sha256_hex(b"abc").to_uppercase())]).is_ok());
    }
    #[test]
    fn fixture_install_swaps_an_open_executable_and_restart_failure_restores_it() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("wisp-v0.9.0-x86_64.exe");
        let sibling = dir.path().join("wisp.exe");
        std::fs::write(&sibling, b"separate install").unwrap();
        std::fs::write(&target, b"old 0.9.0").unwrap();
        let _running = std::fs::File::open(&target).unwrap();
        let bytes = b"new 0.9.1";
        let hash = sha256_hex(bytes);
        install_files(&release(), &target, |url| {
            Ok(if url == "sums" {
                format!("{hash}  wisp-v0.9.1-x86_64.exe\r\n").into_bytes()
            } else {
                bytes.to_vec()
            })
        })
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert_eq!(std::fs::read(old_path(&target)).unwrap(), b"old 0.9.0");
        assert!(!sibling.with_extension("exe.old").exists());
        assert!(restart(&target).is_err()); // Fixture bytes are deliberately not a PE image.
        rollback(&target);
        assert_eq!(std::fs::read(target).unwrap(), b"old 0.9.0");
        assert_eq!(std::fs::read(sibling).unwrap(), b"separate install");
    }
    #[test]
    fn rename_failures_restore_old_executable_and_keep_blocked_backups() {
        for fail_at in [1, 2] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("wisp.exe");
            let new = dir.path().join("wisp.exe.new");
            std::fs::write(&target, b"old").unwrap();
            std::fs::write(&new, b"new").unwrap();
            let mut calls = 0;
            assert!(
                swap_with(&target, &new, |from, to| {
                    calls += 1;
                    if calls == fail_at {
                        Err(std::io::Error::other("injected rename failure"))
                    } else {
                        std::fs::rename(from, to)
                    }
                })
                .is_err()
            );
            assert_eq!(std::fs::read(&target).unwrap(), b"old");
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("wisp.exe");
        std::fs::write(&target, b"old").unwrap();
        std::fs::create_dir(old_path(&target)).unwrap();
        assert!(swap(&target, &dir.path().join("absent")).is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"old");
    }
    #[test]
    fn staging_write_failure_and_cleanup_stay_inside_install_folder() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("install");
        let target = install.join("wisp-portable.exe");
        std::fs::create_dir(&install).unwrap();
        std::fs::create_dir(with_suffix(&target, ".new")).unwrap();
        let hash = sha256_hex(b"new");
        assert!(
            install_files(&release(), &target, |url| Ok(if url == "sums" {
                format!("{hash}  wisp-v0.9.1-x86_64.exe").into_bytes()
            } else {
                b"new".to_vec()
            }))
            .is_err()
        );
        for name in ["wisp.exe.old", "wisp-settings.exe", "wisp-settings.exe.old"] {
            std::fs::write(root.path().join(name), b"outside").unwrap();
            std::fs::write(install.join(name), b"inside").unwrap();
        }
        std::fs::write(&target, b"keep").unwrap();
        std::fs::write(old_path(&target), b"backup").unwrap();
        assert!(cleanup(&target));
        for name in ["wisp.exe.old", "wisp-settings.exe", "wisp-settings.exe.old"] {
            assert!(root.path().join(name).exists());
            assert!(!install.join(name).exists());
        }
        assert!(!old_path(&target).exists());
        assert!(target.exists());
    }
}

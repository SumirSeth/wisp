//! Sends launcher preview requests to qlite or QuickLook.

#[path = "preview/discovery.rs"]
mod discovery;
#[path = "preview/host.rs"]
pub(super) mod host;

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::{io::AsRawHandle, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_PIPE_BUSY, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetPropW, IsWindowVisible};
use windows::core::{HSTRING, Owned, PCWSTR, PWSTR, w};

#[derive(Clone, Copy)]
pub(super) enum Message {
    Toggle,
    Switch,
    Close,
}

impl Message {
    fn line(self, path: &str) -> String {
        let verb = match self {
            Self::Toggle => "Toggle",
            Self::Switch => "Switch",
            Self::Close => "Close",
        };
        format!("QuickLook.App.PipeMessages.{verb}|{path}|\r\n")
    }

    /// `host` is the frame a qlite that takes one shows the preview in.
    pub(super) fn send(self, path: &str, host: Option<&str>) {
        type Request = (Message, String, Option<String>);
        static WORKER: OnceLock<Option<Sender<Request>>> = OnceLock::new();
        let worker = WORKER.get_or_init(|| {
            let (tx, rx) = channel::<Request>();
            thread::Builder::new()
                .name("preview".into())
                .spawn(move || {
                    let pipe = current_user_sid().map(|sid| pipe_name(&sid));
                    let mut route = None;
                    for (message, path, host) in rx {
                        let (pipe, host) = (pipe.as_deref(), host.as_deref());
                        match message {
                            Self::Toggle => route = toggle(pipe, &path, host),
                            Self::Switch => send_followup(pipe, route.as_ref(), message, &path, host),
                            Self::Close => send_followup(pipe, route.take().as_ref(), message, &path, None),
                        }
                    }
                })
                .ok()?;
            Some(tx)
        });
        if let Some(worker) = worker {
            let _ = worker.send((self, path.to_owned(), host.map(str::to_owned)));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum App {
    Qlite,
    QuickLook,
}

impl App {
    fn exe(self) -> &'static str {
        match self {
            Self::Qlite => "qlite.exe",
            Self::QuickLook => "QuickLook.exe",
        }
    }

    fn aumid(self) -> &'static str {
        match self {
            Self::Qlite => "DavidMoffatt.qlite_cd0sdgdwbqzgm!qlite",
            Self::QuickLook => "21090PaddyXu.QuickLook_egxr34yet59cg!Main",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Route {
    Pipe(App),
    QliteCli(Qlite),
}

/// A running qlite.exe reached through its command line.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Qlite {
    exe: PathBuf,
    /// qlite 0.1.9 added `--switch`, `--close` and `--host`. An older qlite
    /// reads them as a file name, so they are used only after a version check.
    follows: bool,
}

impl Qlite {
    fn new(exe: PathBuf) -> Self {
        let follows = file_version(&exe).is_some_and(|version| version >= [0, 1, 9, 0]);
        Self { exe, follows }
    }

    fn command(&self, message: Message, path: &str, host: Option<&str>) -> Command {
        let mut command = Command::new(&self.exe);
        match message {
            Message::Toggle => command.args(["--toggle", path]),
            Message::Switch if self.follows => command.args(["--switch", path]),
            Message::Switch => command.arg(path),
            Message::Close => command.arg("--close"),
        };
        if let Some(spec) = self.hosted(message, host) {
            command.args(["--host", spec]);
        }
        command
    }

    /// The frame this qlite shows `message`'s file in, if it takes one.
    fn hosted<'a>(&self, message: Message, host: Option<&'a str>) -> Option<&'a str> {
        host.filter(|_| self.follows && !matches!(message, Message::Close))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Install {
    Desktop(App, PathBuf),
    Store(App),
}

#[derive(Debug, PartialEq, Eq)]
enum ToggleRoute {
    Running(Route),
    Start(Install),
}

#[derive(Default)]
struct Running {
    qlite: Option<PathBuf>,
    quicklook: bool,
}

fn choose_route(
    qlite: Option<Qlite>,
    quicklook: bool,
    owner: Option<App>,
    installed: impl FnOnce() -> Option<Install>,
) -> Option<ToggleRoute> {
    // The pipe carries no frame, so a qlite that takes one is reached by its command line.
    if owner == Some(App::Qlite) && !qlite.as_ref().is_some_and(|qlite| qlite.follows) {
        return Some(ToggleRoute::Running(Route::Pipe(App::Qlite)));
    }
    if let Some(qlite) = qlite {
        return Some(ToggleRoute::Running(Route::QliteCli(qlite)));
    }
    if quicklook || owner == Some(App::QuickLook) {
        return Some(ToggleRoute::Running(Route::Pipe(App::QuickLook)));
    }
    installed().map(ToggleRoute::Start)
}

fn toggle(pipe: Option<&str>, path: &str, host: Option<&str>) -> Option<Route> {
    let running = discovery::running();
    let connection = connect(pipe, Duration::from_millis(400));
    let owner = connection.as_ref().map(|(owner, _)| *owner);
    // A scripted run names its own qlite.exe, whichever one runs in the session.
    let qlite = crate::util::perf::hook("WISP_PREVIEW_QLITE")
        .map(PathBuf::from)
        .or(running.qlite)
        .map(Qlite::new);
    let route = choose_route(qlite, running.quicklook, owner, discovery::installed)?;
    match route {
        ToggleRoute::Running(Route::Pipe(app)) => write_message(connection?, app, Message::Toggle, path),
        ToggleRoute::Running(Route::QliteCli(qlite)) => {
            drop(connection);
            toggle_qlite(qlite, path, host)
        }
        ToggleRoute::Start(Install::Desktop(App::Qlite, exe)) => {
            drop(connection);
            toggle_qlite(Qlite::new(exe), path, host)
        }
        ToggleRoute::Start(install) => {
            // Release any open pipe before starting an app.
            drop(connection);
            start(install, pipe, path, host)
        }
    }
}

fn start(install: Install, pipe: Option<&str>, path: &str, host: Option<&str>) -> Option<Route> {
    let app = match install {
        Install::Store(app) => {
            spawn(&mut store_command(app))?;
            app
        }
        Install::Desktop(app, exe) => {
            spawn(&mut Command::new(exe))?;
            app
        }
    };
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if let Some(connection) = connect(pipe, Duration::ZERO)
            && connection.0 == app
        {
            return write_message(connection, app, Message::Toggle, path);
        }
        // The qlite Store app can run with QuickLook compatibility turned off.
        if app == App::Qlite
            && let Some(exe) = discovery::running().qlite
        {
            return toggle_qlite(Qlite::new(exe), path, host);
        }
        thread::sleep(Duration::from_millis(150).min(deadline.saturating_duration_since(Instant::now())));
    }
    None
}

fn send_followup(pipe: Option<&str>, route: Option<&Route>, message: Message, path: &str, host: Option<&str>) {
    match route {
        Some(Route::Pipe(app)) => {
            if let Some(connection) = connect(pipe, Duration::from_millis(400)) {
                write_message(connection, *app, message, path);
            }
        }
        // These leave pinned previews alone and open nothing.
        Some(Route::QliteCli(qlite)) if qlite.follows => {
            spawn(&mut qlite.command(message, path, host));
        }
        Some(Route::QliteCli(qlite)) if matches!(message, Message::Switch) && qlite_preview_open() => {
            spawn(&mut qlite.command(message, path, None));
        }
        // Toggling the last requested path could replace a Preview the user moved elsewhere.
        Some(Route::QliteCli(_)) | None => {}
    }
}

fn qlite_preview_open() -> bool {
    // qlite can keep a hidden Viewer process or leave pinned Previews open.
    let mut after = None;
    unsafe {
        while let Ok(hwnd) = FindWindowExW(None, after, w!("qlite_window"), None) {
            if IsWindowVisible(hwnd).as_bool() && GetPropW(hwnd, w!("qlite_pinned")).is_invalid() {
                return true;
            }
            after = Some(hwnd);
        }
    }
    false
}

fn toggle_qlite(qlite: Qlite, path: &str, host: Option<&str>) -> Option<Route> {
    // Told before qlite starts, so the launcher sets off for the frame at once.
    let hosted = qlite.hosted(Message::Toggle, host).is_some();
    if hosted {
        host::post(host::STARTED);
    }
    if spawn(&mut qlite.command(Message::Toggle, path, host)).is_none() {
        if hosted {
            host::post(host::CLOSED);
        }
        return None;
    }
    Some(Route::QliteCli(qlite))
}

/// The four parts of an exe's fixed file version.
fn file_version(exe: &Path) -> Option<[u16; 4]> {
    let exe = HSTRING::from(exe.as_os_str());
    let exe = PCWSTR(exe.as_ptr());
    unsafe {
        let size = GetFileVersionInfoSizeW(exe, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(exe, None, size, data.as_mut_ptr().cast()).ok()?;
        let mut info = std::ptr::null_mut();
        let mut len = 0;
        if !VerQueryValueW(data.as_ptr().cast(), w!("\\"), &mut info, &mut len).as_bool()
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let info = &*info.cast::<VS_FIXEDFILEINFO>();
        let part = |word: u32, high: bool| if high { (word >> 16) as u16 } else { word as u16 };
        Some([
            part(info.dwFileVersionMS, true),
            part(info.dwFileVersionMS, false),
            part(info.dwFileVersionLS, true),
            part(info.dwFileVersionLS, false),
        ])
    }
}

fn store_command(app: App) -> Command {
    let mut command = Command::new("explorer.exe");
    command.arg(format!(r"shell:AppsFolder\{}", app.aumid()));
    command
}

fn spawn(command: &mut Command) -> Option<()> {
    // The previewer outlives this request, so it must not hold Wisp's handles.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .ok()?;
    Some(())
}

fn pipe_name(sid: &str) -> String {
    format!(r"\\.\pipe\QuickLook.App.Pipe.{sid}")
}

fn connect(pipe: Option<&str>, busy_wait: Duration) -> Option<(App, File)> {
    let pipe = pipe?;
    let deadline = Instant::now() + busy_wait;
    loop {
        match OpenOptions::new().write(true).open(pipe) {
            Ok(file) => return identify_connection(file),
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

fn identify_connection(file: File) -> Option<(App, File)> {
    let mut pid = 0;
    unsafe { GetNamedPipeServerProcessId(HANDLE(file.as_raw_handle()), &mut pid) }.ok()?;
    let app = discovery::pipe_owner(pid)?;
    Some((app, file))
}

fn write_message((owner, mut file): (App, File), app: App, message: Message, path: &str) -> Option<Route> {
    // The pipe can change hands between messages.
    if owner != app {
        return None;
    }
    file.write_all(message.line(path).as_bytes()).ok()?;
    Some(Route::Pipe(app))
}

fn current_user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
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

static AVAILABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// qlite or QuickLook ran or was installed when last looked, so Ctrl+Y has
/// something to open.
pub fn available() -> bool {
    AVAILABLE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Looks again for `available`, on a thread of its own.
pub fn look_for_previewer() {
    std::thread::spawn(|| {
        let running = discovery::running();
        let found = running.qlite.is_some() || running.quicklook || discovery::installed().is_some();
        AVAILABLE.store(found, std::sync::atomic::Ordering::Relaxed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qlite(follows: bool) -> Qlite {
        Qlite {
            exe: PathBuf::from(r"C:\My Apps\qlite.exe"),
            follows,
        }
    }

    #[test]
    fn running_qlite_takes_priority_over_quicklook_and_installs() {
        for (owner, expected) in [
            (Some(App::Qlite), Route::Pipe(App::Qlite)),
            (Some(App::QuickLook), Route::QliteCli(qlite(false))),
            (None, Route::QliteCli(qlite(false))),
        ] {
            assert_eq!(
                choose_route(Some(qlite(false)), true, owner, || panic!("a previewer is running")),
                Some(ToggleRoute::Running(expected))
            );
        }
    }

    #[test]
    fn a_qlite_that_takes_a_frame_is_reached_by_its_command_line() {
        for owner in [Some(App::Qlite), Some(App::QuickLook), None] {
            assert_eq!(
                choose_route(Some(qlite(true)), false, owner, || panic!("qlite is running")),
                Some(ToggleRoute::Running(Route::QliteCli(qlite(true))))
            );
        }
        // Its exe could not be found: the pipe still reaches it.
        assert_eq!(
            choose_route(None, false, Some(App::Qlite), || panic!("qlite holds the pipe")),
            Some(ToggleRoute::Running(Route::Pipe(App::Qlite)))
        );
    }

    #[test]
    fn running_quicklook_takes_priority_over_installed_qlite() {
        assert_eq!(
            choose_route(None, true, Some(App::QuickLook), || panic!("QuickLook is running")),
            Some(ToggleRoute::Running(Route::Pipe(App::QuickLook)))
        );
    }

    #[test]
    fn an_install_is_used_only_when_neither_previewer_is_running() {
        for app in [App::Qlite, App::QuickLook] {
            assert_eq!(
                choose_route(None, false, None, || Some(Install::Store(app))),
                Some(ToggleRoute::Start(Install::Store(app)))
            );
        }
        assert_eq!(choose_route(None, false, None, || None), None);
    }

    #[test]
    fn qlite_commands_pass_the_path_as_one_argument() {
        let path = r"C:\Some Files\café.png";
        let spec = r"frame=0,0,900,640;corners=round;ready=Local\Wisp.Preview.Ready.1";
        let args = |follows, message, host| {
            let qlite = qlite(follows);
            let command = qlite.command(message, path, host);
            assert_eq!(command.get_program(), qlite.exe.as_os_str());
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        for follows in [false, true] {
            assert_eq!(args(follows, Message::Toggle, None), ["--toggle", path]);
        }
        assert_eq!(args(false, Message::Switch, None), [path]);
        assert_eq!(args(true, Message::Switch, None), ["--switch", path]);
        assert_eq!(args(true, Message::Close, None), ["--close"]);
        // Only a qlite that knows `--host` gets the frame, after the file.
        assert_eq!(
            args(true, Message::Toggle, Some(spec)),
            ["--toggle", path, "--host", spec]
        );
        assert_eq!(
            args(true, Message::Switch, Some(spec)),
            ["--switch", path, "--host", spec]
        );
        assert_eq!(args(true, Message::Close, Some(spec)), ["--close"]);
        assert_eq!(args(false, Message::Toggle, Some(spec)), ["--toggle", path]);
        assert_eq!(args(false, Message::Switch, Some(spec)), [path]);
    }

    #[test]
    fn reads_an_exes_file_version() {
        let explorer = file_version(Path::new(r"C:\Windows\explorer.exe")).expect("explorer version");
        // Without a manifest Windows reports its own files as 6.2, but the build is real.
        assert!(explorer[2] >= 10240, "{explorer:?}");
        assert_eq!(file_version(Path::new(r"C:\no such\qlite.exe")), None);
    }

    #[test]
    fn store_commands_open_the_apps_folder_entry() {
        for (app, arg) in [
            (App::Qlite, r"shell:AppsFolder\DavidMoffatt.qlite_cd0sdgdwbqzgm!qlite"),
            (
                App::QuickLook,
                r"shell:AppsFolder\21090PaddyXu.QuickLook_egxr34yet59cg!Main",
            ),
        ] {
            let command = store_command(app);
            assert_eq!(command.get_program(), "explorer.exe");
            assert_eq!(command.get_args().collect::<Vec<_>>(), [arg]);
        }
    }

    #[test]
    fn preview_lines_use_utf8_and_empty_options() {
        assert_eq!(
            Message::Toggle.line(r"C:\a b\x.jpg").as_bytes(),
            b"QuickLook.App.PipeMessages.Toggle|C:\\a b\\x.jpg|\r\n"
        );
        assert_eq!(
            Message::Switch.line("C:\\caf\u{e9}.jpg").as_bytes(),
            b"QuickLook.App.PipeMessages.Switch|C:\\caf\xc3\xa9.jpg|\r\n"
        );
        assert_eq!(Message::Close.line(""), "QuickLook.App.PipeMessages.Close||\r\n");
    }

    #[test]
    fn pipe_name_includes_the_user_sid() {
        assert_eq!(pipe_name("S-1-5-21-42"), r"\\.\pipe\QuickLook.App.Pipe.S-1-5-21-42");
    }

    #[test]
    fn reads_the_process_user_sid() {
        let sid = current_user_sid().expect("process user SID");
        assert!(sid.starts_with("S-1-"));
    }
}

//! qlite's `--host` protocol: the preview opens in a frame Wisp picks, in
//! Wisp's colours, and qlite signals two named events, `ready` once its first
//! frame is on screen and `closed` when the preview closes. The launcher's
//! own window takes the frame's shape first, so the preview lands on it.

use std::ffi::c_void;
use std::fmt::Write;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HANDLE, HLOCAL, HWND, LPARAM, LocalFree, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE, RedrawWindow};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateEventW, GetCurrentThreadId, INFINITE, RegisterWaitForSingleObject, UnregisterWaitEx,
    WT_EXECUTEINWAITTHREAD,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState, VIRTUAL_KEY};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GWL_EXSTYLE, GetClassNameW, GetPropW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, LWA_ALPHA, PostMessageW, RemovePropW,
    SM_CYVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageTimeoutW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetPropW, SetWindowLongPtrW, SetWindowPos, WM_CLOSE, WM_KEYDOWN,
    WS_EX_LAYERED, WS_EX_NOACTIVATE,
};
use windows::core::{BOOL, HSTRING, Owned, PCWSTR, w};

use crate::messages::WM_APP_PREVIEW;
use crate::theme::Palette;

/// `WM_APP_PREVIEW`'s WPARAM: qlite took a hosted toggle.
pub const STARTED: usize = 0;
/// qlite's first frame is on screen.
pub const READY: usize = 1;
/// The hosted preview closed.
pub const CLOSED: usize = 2;
/// A wait for `ready` ran out.
pub const WAITED: usize = 3;

/// A low label lets the preview, which runs at low integrity, set the events.
const LOW_LABEL: PCWSTR = w!("S:(ML;;NW;;;LW)");

/// Between the frame and the screen's edges, in DIPs.
const MARGIN: f32 = 16.0;
/// The frame's width as a share of the work area's, within these DIPs. It
/// is never narrower than the launcher.
const WIDTH_SHARE: f32 = 0.62;
const WIDTH: (f32, f32) = (760.0, 1600.0);
/// Its height likewise.
const HEIGHT_SHARE: f32 = 0.78;
const HEIGHT: (f32, f32) = (540.0, 1200.0);
/// How far below the screens qlite first shows the preview, in pixels.
const PARK: i32 = 64;
/// The class of qlite's preview window.
const CLASS: &str = "qlite_window";
/// How long a key waits for a busy preview.
const KEY_MS: u32 = 200;
/// How long the preview takes to show through the launcher's fill.
const MIRROR_MS: f32 = 110.0;
/// How long after Wisp closes a preview its `closed` may take to come.
const OWN_CLOSE: Duration = Duration::from_millis(500);

/// The window the worker and the event waits post to, kept as a number
/// because a window handle can't move between threads.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// Tells the launcher's window what happened to a hosted preview.
pub fn post(what: usize) {
    let hwnd = WINDOW.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), WM_APP_PREVIEW, WPARAM(what), LPARAM(0));
        }
    }
}

/// Where the preview goes: a size fit for a document, centred on `launcher`
/// and kept inside `work`, so the launcher grows into it where it stands.
/// `launcher` is its tallest rectangle, so the frame is the same however
/// many results show. All in physical pixels; `scale` is the monitor's.
pub fn frame(launcher: RECT, work: RECT, scale: f32) -> RECT {
    let px = |dips: f32| (dips * scale).round() as i32;
    let margin = px(MARGIN)
        .min((work.right - work.left) / 8)
        .min((work.bottom - work.top) / 8);
    let (room_w, room_h) = (work.right - work.left - 2 * margin, work.bottom - work.top - 2 * margin);
    let wanted = ((work.right - work.left) as f32 * WIDTH_SHARE).round() as i32;
    let width = wanted.clamp(px(WIDTH.0), px(WIDTH.1)).min(room_w).max(1);
    let wanted = ((work.bottom - work.top) as f32 * HEIGHT_SHARE).round() as i32;
    let height = wanted.clamp(px(HEIGHT.0), px(HEIGHT.1)).min(room_h).max(1);
    let place = |from: i32, to: i32, len: i32, low: i32, room: i32| {
        ((from + to - len) / 2).clamp(low + margin, low + margin + room - len)
    };
    let left = place(launcher.left, launcher.right, width, work.left, room_w);
    let top = place(launcher.top, launcher.bottom, height, work.top, room_h);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// `travel` of the way from `from` to `to`.
pub fn between(from: RECT, to: RECT, travel: f32) -> RECT {
    let mix = |a: i32, b: i32| (a as f32 + (b - a) as f32 * travel.clamp(0.0, 1.0)).round() as i32;
    RECT {
        left: mix(from.left, to.left),
        top: mix(from.top, to.top),
        right: mix(from.right, to.right),
        bottom: mix(from.bottom, to.bottom),
    }
}

/// The colours qlite draws its own parts in, as `0xRRGGBB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colours {
    bg: u32,
    text: u32,
    accent: u32,
}

impl Colours {
    /// The launcher's colours, with its fill made opaque: the preview has no
    /// backdrop behind it.
    pub fn of(palette: &Palette) -> Self {
        let hex = |c: D2D1_COLOR_F, below: D2D1_COLOR_F| {
            let part =
                |top: f32, below: f32| ((top * c.a + below * (1.0 - c.a)).clamp(0.0, 1.0) * 255.0).round() as u32;
            part(c.r, below.r) << 16 | part(c.g, below.g) << 8 | part(c.b, below.b)
        };
        let solid = palette.background_solid;
        Self {
            bg: hex(palette.background, solid),
            text: hex(palette.text, solid),
            accent: hex(palette.accent, solid),
        }
    }

    /// The preview's background, which the launcher's own fill turns into.
    pub fn fill(self) -> D2D1_COLOR_F {
        let [_, r, g, b] = self.bg.to_be_bytes().map(|part| part as f32 / 255.0);
        D2D1_COLOR_F { r, g, b, a: 1.0 }
    }

    fn dark(self) -> bool {
        let [_, r, g, b] = self.bg.to_be_bytes();
        let [r, g, b] = [r, g, b].map(u32::from);
        299 * r + 587 * g + 114 * b < 128_000
    }
}

fn spec(frame: RECT, colours: Colours, ready: &str, closed: &str) -> String {
    let mut spec = String::with_capacity(192);
    let _ = write!(
        spec,
        "frame={},{},{},{};corners=round;theme={};bg=#{:06X};text=#{:06X};accent=#{:06X};ready={ready};closed={closed}",
        frame.left,
        frame.top,
        frame.right - frame.left,
        frame.bottom - frame.top,
        if colours.dark() { "dark" } else { "light" },
        colours.bg,
        colours.text,
        colours.accent,
    );
    spec
}

/// `Local\Wisp.Preview.Ready.1234`: one name per Wisp process, and per
/// channel, so Nightly and stable never share an event.
fn event_name(what: &str, pid: u32) -> String {
    let channel = if crate::channel::NIGHTLY { ".Nightly" } else { "" };
    format!(r"Local\Wisp{channel}.Preview.{what}.{pid}")
}

/// A named auto-reset event qlite sets, and the wait that posts `what` to
/// the launcher each time it does.
struct Signal {
    name: String,
    _event: Owned<HANDLE>,
    wait: HANDLE,
}

impl Signal {
    fn new(name: String, what: usize) -> Option<Self> {
        unsafe {
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(LOW_LABEL, SDDL_REVISION_1, &mut descriptor, None)
                .ok()?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: BOOL(0),
            };
            let event = CreateEventW(Some(&attributes), false, false, &HSTRING::from(name.as_str()));
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            let event = Owned::new(event.ok()?);
            let mut wait = HANDLE::default();
            RegisterWaitForSingleObject(
                &mut wait,
                *event,
                Some(signalled),
                Some(what as *const c_void),
                INFINITE,
                WT_EXECUTEINWAITTHREAD,
            )
            .ok()?;
            Some(Self {
                name,
                _event: event,
                wait,
            })
        }
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // Waits for a callback in flight, so none outlives the event.
        unsafe {
            let _ = UnregisterWaitEx(self.wait, Some(HANDLE(-1isize as _)));
        }
    }
}

unsafe extern "system" fn signalled(what: *mut c_void, _timed_out: bool) {
    post(what as usize);
}

/// The lowest edge of any screen.
fn screens_bottom() -> i32 {
    unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
}

/// Where qlite first shows the preview: below every screen, so none of it
/// shows before the launcher has its shape.
fn parked(frame: RECT) -> RECT {
    let below = screens_bottom() + PARK;
    RECT {
        top: below,
        bottom: below + frame.bottom - frame.top,
        ..frame
    }
}

/// What a preview in Wisp's frame carries, one name per channel: a Wisp
/// that starts gives back only the previews its own channel left behind.
const MARK: PCWSTR = if crate::channel::NIGHTLY {
    w!("Wisp.Nightly.Preview")
} else {
    w!("Wisp.Preview")
};

/// qlite's preview window. qlite opens it out of sight; Wisp brings it on
/// screen once the launcher has taken its shape.
pub struct Window {
    hwnd: HWND,
    /// Its extended style as qlite made it.
    style: isize,
    parked: RECT,
    /// Wisp has changed that style and moved it.
    veiled: bool,
}

/// Gives qlite back a preview left in its frame by a Wisp of this channel
/// that did not get to quit.
pub fn reclaim() {
    let hosted = (WS_EX_LAYERED | WS_EX_NOACTIVATE).0 as isize;
    let mut after = None;
    unsafe {
        while let Ok(hwnd) = FindWindowExW(None, after, w!("qlite_window"), None) {
            after = Some(hwnd);
            if GetPropW(hwnd, MARK).is_invalid() {
                continue;
            }
            let _ = RemovePropW(hwnd, MARK);
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !hosted);
            if IsWindowVisible(hwnd).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

struct Search {
    frame: RECT,
    below: i32,
    found: Option<HWND>,
}

unsafe extern "system" fn at_parked(hwnd: HWND, search: LPARAM) -> BOOL {
    let search = unsafe { &mut *(search.0 as *mut Search) };
    let mut rect = RECT::default();
    let mut class = [0u16; 32];
    unsafe {
        if IsWindowVisible(hwnd).as_bool()
            && GetWindowRect(hwnd, &mut rect).is_ok()
            && (rect.top >= search.below || rect == search.frame)
        {
            let len = GetClassNameW(hwnd, &mut class) as usize;
            if String::from_utf16_lossy(&class[..len]) == CLASS {
                search.found = Some(hwnd);
                return BOOL(0);
            }
        }
    }
    BOOL(1)
}

impl Window {
    /// The preview qlite showed below the screens, where no other window
    /// is, whatever size it gave it there. One it has since moved into
    /// `frame` itself, following the selection, is that preview too.
    fn find(parked: RECT, frame: RECT) -> Option<Self> {
        let mut search = Search {
            frame,
            below: screens_bottom(),
            found: None,
        };
        unsafe {
            // Stopping at the window found reads as an error.
            let _ = EnumWindows(Some(at_parked), LPARAM(&raw mut search as isize));
            let hwnd = search.found?;
            Some(Self {
                hwnd,
                style: GetWindowLongPtrW(hwnd, GWL_EXSTYLE),
                parked,
                veiled: false,
            })
        }
    }

    fn alpha(&self, alpha: u8) {
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
    }

    /// Puts the preview in `frame`, too faint to see. Windows draws it all
    /// the same, which a mirror of it needs: there is no picture of a window
    /// that was never drawn on a screen. From here a click in it leaves the
    /// keyboard with the launcher.
    pub fn veil(&mut self, frame: RECT) {
        self.veiled = true;
        unsafe {
            let _ = SetPropW(self.hwnd, MARK, Some(HANDLE(1 as _)));
            SetWindowLongPtrW(
                self.hwnd,
                GWL_EXSTYLE,
                self.style | (WS_EX_LAYERED | WS_EX_NOACTIVATE).0 as isize,
            );
        }
        self.alpha(1);
        self.place(frame, SWP_NOACTIVATE);
        // The new style starts from an empty picture: qlite draws it again.
        unsafe {
            let _ = RedrawWindow(
                Some(self.hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME,
            );
        }
    }

    /// Shows the preview in `frame`, above the launcher.
    pub fn show(&self, frame: RECT) {
        self.alpha(u8::MAX);
        self.place(frame, SWP_NOACTIVATE);
    }

    pub fn hide(&self) {
        self.alpha(1);
    }

    fn place(&self, rect: RECT, flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                flags,
            );
        }
    }

    /// Gives the window, which qlite has hidden, back as qlite made it.
    pub fn restore(self) {
        unsafe {
            let _ = RemovePropW(self.hwnd, MARK);
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, self.style);
        }
    }

    /// Closes the preview, as its own close box would. Out of sight first:
    /// its own style would show it.
    pub fn close(self) {
        if self.veiled {
            self.place(self.parked, SWP_NOACTIVATE | SWP_NOZORDER);
            unsafe {
                let _ = RemovePropW(self.hwnd, MARK);
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, self.style);
            }
        }
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// Whether `hwnd` is the preview's window, or another of qlite's, such
    /// as a menu of its.
    pub fn owns(&self, hwnd: HWND) -> bool {
        let process = |hwnd| {
            let mut process = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
            process
        };
        hwnd == self.hwnd || (!hwnd.is_invalid() && process(hwnd) == process(self.hwnd))
    }

    /// Runs `with` while the preview's thread shares the launcher's keyboard
    /// and focus.
    fn sharing(&self, with: impl FnOnce()) {
        unsafe {
            let (ours, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(self.hwnd, None));
            let shared = AttachThreadInput(theirs, ours, true).as_bool();
            with();
            if shared {
                let _ = AttachThreadInput(theirs, ours, false);
            }
        }
    }

    /// Presses `key` in the preview, which asks its own thread whether Ctrl
    /// is held: it is told what the launcher's keyboard holds.
    pub fn key(&self, key: VIRTUAL_KEY) {
        let mut held = [0; 256];
        if unsafe { GetKeyboardState(&mut held) }.is_err() {
            return;
        }
        self.sharing(|| unsafe {
            let _ = SetKeyboardState(&held);
            SendMessageTimeoutW(
                self.hwnd,
                WM_KEYDOWN,
                WPARAM(key.0 as usize),
                LPARAM(1),
                SMTO_ABORTIFHUNG,
                KEY_MS,
                None,
            );
        });
    }

    /// Takes the keyboard back for `launcher`, which Windows allows the
    /// thread that has it.
    pub fn give_focus(&self, launcher: HWND) {
        self.sharing(|| unsafe {
            let _ = SetForegroundWindow(launcher);
        });
    }

    /// Passes the preview a wheel turn that reached the launcher.
    pub fn wheel(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), msg, wparam, lparam);
        }
    }
}

/// qlite's preview drawn inside the launcher's window, by Windows, while the
/// launcher changes shape around it.
pub struct Mirror(isize);

impl Mirror {
    pub fn new(onto: HWND, of: &Window) -> Option<Self> {
        unsafe { DwmRegisterThumbnail(onto, of.hwnd) }.ok().map(Self)
    }

    /// Shows the preview across a window of `size`, from its top and at one
    /// scale both ways, so it grows without stretching. `frame` is the
    /// preview's own size.
    pub fn show(&self, size: (i32, i32), frame: RECT, opacity: f32) {
        let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
        let scale = size.0 as f32 / width.max(1) as f32;
        let shown = ((size.1 as f32 / scale.max(0.001)).round() as i32).clamp(1, height.max(1));
        let properties = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: RECT {
                left: 0,
                top: 0,
                right: size.0,
                bottom: (shown as f32 * scale).round() as i32,
            },
            rcSource: RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: shown,
            },
            opacity: (opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
            fVisible: BOOL(1),
            fSourceClientAreaOnly: BOOL(1),
        };
        unsafe {
            let _ = DwmUpdateThumbnailProperties(self.0, &properties);
        }
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Growing into the frame, or waiting there for qlite.
    Entering,
    /// The preview is on screen over its mirror, for a frame.
    Landing,
    /// The preview is in the frame, the launcher beneath it.
    Landed,
    /// The mirror is back under the preview, for a frame.
    Lifting,
    /// Shrinking back into the launcher.
    Leaving,
}

/// The launcher's window as the preview's frame: it grows into the frame
/// with the preview showing through, and shrinks back out of it.
pub struct Shape {
    pub frame: RECT,
    /// The preview's background, which the launcher's fill turns into.
    pub fill: D2D1_COLOR_F,
    pub stage: Stage,
    /// 0 is the launcher, 1 the frame.
    pub shown: f32,
    from: RECT,
    from_shown: f32,
    start: Instant,
    settled: bool,
    pub window: Option<Window>,
    mirror: Option<(Mirror, Instant)>,
    /// A selection made before qlite could follow it.
    pub held: bool,
    /// qlite has said the preview is on screen.
    pub ready: bool,
    /// Looks for a preview that had not.
    pub waits: u8,
}

impl Shape {
    pub fn new(frame: RECT, fill: D2D1_COLOR_F, from: RECT) -> Self {
        Self {
            frame,
            fill,
            stage: Stage::Entering,
            shown: 0.0,
            from,
            from_shown: 0.0,
            start: Instant::now(),
            settled: false,
            window: None,
            mirror: None,
            held: false,
            ready: false,
            waits: 0,
        }
    }

    /// Turns back towards the launcher, from `from`.
    pub fn leave(&mut self, from: RECT) {
        (self.stage, self.from, self.from_shown) = (Stage::Leaving, from, self.shown);
        (self.start, self.settled) = (Instant::now(), false);
    }

    /// Where the window is now, and whether it has arrived. `launcher` is
    /// where a leaving one is headed. Not `animated`, it arrives at once.
    pub fn step(&mut self, launcher: RECT, animated: bool) -> (RECT, bool) {
        let entering = self.stage != Stage::Leaving;
        let clock = if animated {
            let elapsed = self.start.elapsed().as_secs_f32() * 1000.0 / crate::util::perf::slowdown();
            crate::morph::clock(elapsed, entering)
        } else {
            crate::morph::Clock::END
        };
        let (to, target) = if entering { (self.frame, 1.0) } else { (launcher, 0.0) };
        self.shown = self.from_shown + (target - self.from_shown) * clock.fade;
        self.settled = clock.done;
        (between(self.from, to, clock.travel), clock.done)
    }

    pub fn mirror(&mut self, mirror: Option<Mirror>) {
        self.mirror = mirror.map(|mirror| (mirror, Instant::now()));
    }

    pub fn mirrored(&self) -> bool {
        self.mirror.is_some()
    }

    /// How much of the preview shows through the launcher's fill.
    fn through(&self, animated: bool) -> f32 {
        match (&self.mirror, self.stage) {
            (None, _) => 0.0,
            (_, Stage::Leaving) => self.shown,
            (Some((_, since)), Stage::Entering) if animated => {
                let elapsed = since.elapsed().as_secs_f32() * 1000.0 / crate::util::perf::slowdown();
                (elapsed / MIRROR_MS).min(1.0)
            }
            _ => 1.0,
        }
    }

    /// Draws the mirror for a window of `size`.
    pub fn reflect(&self, size: (i32, i32), animated: bool) {
        if let Some((mirror, _)) = &self.mirror {
            mirror.show(size, self.frame, self.through(animated));
        }
    }

    /// The launcher is the frame and the preview shows in full: the real one
    /// can take its mirror's place.
    pub fn arrived(&self, animated: bool) -> bool {
        self.stage == Stage::Entering
            && self.settled
            && self.window.is_some()
            && (self.mirror.is_none() || self.through(animated) >= 1.0)
    }

    pub fn animating(&self) -> bool {
        match self.stage {
            Stage::Entering => !self.settled || self.window.is_some(),
            Stage::Landed => false,
            Stage::Landing | Stage::Lifting | Stage::Leaving => true,
        }
    }
}

/// What Wisp knows about the preview in its frame.
pub struct Host {
    /// `None` when Windows refused the events: previews then open unhosted.
    signals: Option<[Signal; 2]>,
    /// The last request.
    request: Option<Request>,
    /// A toggle that opens a preview, until qlite takes it.
    armed: bool,
    /// A preview is in the frame, until `closed`.
    showing: bool,
    /// Wisp closed a preview: until then its `closed` is no news.
    closing: Option<Instant>,
    /// Wisp closed a preview it had no window of yet.
    unseen: bool,
}

struct Request {
    frame: RECT,
    parked: RECT,
    /// Opens the preview out of sight.
    open: String,
    /// Keeps the preview in the frame as it follows the selection.
    follow: String,
}

impl Host {
    pub fn new(window: HWND) -> Self {
        WINDOW.store(window.0 as isize, Ordering::Relaxed);
        let pid = std::process::id();
        let signals = Signal::new(event_name("Ready", pid), READY)
            .zip(Signal::new(event_name("Closed", pid), CLOSED))
            .map(|(ready, closed)| [ready, closed]);
        Self {
            signals,
            request: None,
            armed: false,
            showing: false,
            closing: None,
            unseen: false,
        }
    }

    /// The spec for a toggle that opens a preview meant for `frame`.
    pub fn toggle(&mut self, frame: RECT, colours: Colours) -> Option<&str> {
        let [ready, closed] = self.signals.as_ref()?;
        let parked = parked(frame);
        let request = self.request.insert(Request {
            frame,
            parked,
            open: spec(parked, colours, &ready.name, &closed.name),
            follow: spec(frame, colours, &ready.name, &closed.name),
        });
        (self.armed, self.showing, self.unseen) = (true, false, false);
        Some(&request.open)
    }

    /// The spec a switch carries, so the preview stays in its frame.
    pub fn spec(&self) -> Option<&str> {
        self.request.as_ref().map(|request| request.follow.as_str())
    }

    /// qlite took the toggle: the frame its preview is meant for.
    pub fn started(&mut self) -> Option<RECT> {
        if !std::mem::take(&mut self.armed) {
            return None;
        }
        self.showing = true;
        self.request.as_ref().map(|request| request.frame)
    }

    /// The window qlite has shown the preview in, if it has.
    pub fn window(&self) -> Option<Window> {
        let request = self.request.as_ref()?;
        Window::find(request.parked, request.frame)
    }

    pub fn showing(&self) -> bool {
        self.armed || self.showing
    }

    /// Wisp closes the preview itself. `seen` is whether it had its window:
    /// one it never saw is closed when it turns up.
    pub fn close(&mut self, seen: bool) {
        (self.armed, self.showing, self.unseen) = (false, false, !seen);
        self.closing = Some(Instant::now());
    }

    /// Whether a preview Wisp closed before seeing it may have turned up.
    pub fn unseen(&mut self) -> bool {
        std::mem::take(&mut self.unseen)
    }

    /// The preview closed. Returns whether that is news: it was the one in
    /// Wisp's frame, and not Wisp's own doing.
    pub fn closed(&mut self) -> bool {
        if self.closing.take().is_some_and(|since| since.elapsed() < OWN_CLOSE) {
            return false;
        }
        self.armed = false;
        std::mem::take(&mut self.showing)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        WINDOW.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn inside(inner: RECT, outer: RECT) -> bool {
        inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
    }

    #[test]
    fn the_frame_is_centred_on_the_launcher_inside_the_work_area() {
        for scale in [1.0, 1.5, 2.0] {
            let px = |dips: i32| (dips as f32 * scale) as i32;
            let work = rect(0, 0, px(1920), px(1032));
            // A quarter of the way down: the frame grows evenly around it.
            let centred = rect(px(620), px(258), px(1300), px(730));
            let placed = frame(centred, work, scale);
            // Most of the work area, whatever the scale.
            let (width, height) = (placed.right - placed.left, placed.bottom - placed.top);
            assert!(
                (width - px(1190)).abs() <= 2 && (height - px(805)).abs() <= 2,
                "{placed:?}"
            );
            assert!((placed.left + placed.right - centred.left - centred.right).abs() <= 1);
            assert!((placed.top + placed.bottom - centred.top - centred.bottom).abs() <= 1);
            // Resting on the bottom edge: the frame stays inside, and grows upward.
            let bottom = rect(px(620), px(556), px(1300), px(1028));
            let placed = frame(bottom, work, scale);
            assert_eq!(placed.bottom, work.bottom - px(16));
            assert!(inside(placed, work), "{placed:?}");
        }
    }

    #[test]
    fn the_frame_follows_the_monitor_and_fits_a_small_one() {
        // A second monitor left of the primary, with negative coordinates.
        let work = rect(-2560, 0, 0, 1400);
        let launcher = rect(-1620, 350, -940, 822);
        let placed = frame(launcher, work, 1.0);
        assert!(inside(placed, work), "{placed:?}");
        assert!((placed.left + placed.right - launcher.left - launcher.right).abs() <= 1);
        // A work area smaller than the frame it would like, at 150%.
        let small = rect(0, 0, 1280, 720);
        let placed = frame(rect(130, 180, 1150, 700), small, 1.5);
        assert!(inside(placed, small), "{placed:?}");
        assert!(
            placed.right - placed.left >= 1000 && placed.bottom - placed.top >= 600,
            "{placed:?}"
        );
        // Beside a side dock the launcher is off-centre: the frame stays on screen.
        let side = frame(rect(8, 200, 688, 672), rect(0, 0, 1920, 1080), 1.0);
        assert_eq!(side.left, 16);
        // Travel between two rectangles starts and ends on them.
        assert_eq!(between(launcher, placed, 0.0), launcher);
        assert_eq!(between(launcher, placed, 1.0), placed);
        assert_eq!(
            between(rect(0, 0, 10, 10), rect(10, 20, 30, 40), 0.5),
            rect(5, 10, 20, 25)
        );
    }

    #[test]
    fn the_spec_is_one_qlite_reads() {
        let dark = Colours {
            bg: 0x1C1B21,
            text: 0xF4F3F8,
            accent: 0x22D3EE,
        };
        assert_eq!(
            spec(rect(-120, 80, 780, 720), dark, r"Local\a", r"Local\b"),
            r"frame=-120,80,900,640;corners=round;theme=dark;bg=#1C1B21;text=#F4F3F8;accent=#22D3EE;ready=Local\a;closed=Local\b"
        );
        let light = Colours {
            bg: 0xF7F7FA,
            text: 0x00001F,
            accent: 0x0891B2,
        };
        assert!(spec(rect(0, 0, 1, 1), light, "r", "c").contains(";theme=light;bg=#F7F7FA;text=#00001F;"));
    }

    #[test]
    fn colours_come_from_the_palette_made_opaque() {
        for dark in [true, false] {
            let solid = Colours::of(&Palette::new(dark, false));
            let translucent = Colours::of(&Palette::new(dark, true));
            assert_eq!(solid.dark(), dark);
            assert_eq!(translucent.dark(), dark);
            assert_eq!(solid.text, translucent.text);
        }
        let solid = Colours::of(&Palette::new(true, false));
        assert_eq!(solid.bg, 0x1F1E24);
        let fill = solid.fill();
        assert_eq!(
            (fill.r, fill.g, fill.b, fill.a),
            (31.0 / 255.0, 30.0 / 255.0, 36.0 / 255.0, 1.0)
        );
    }

    #[test]
    fn event_names_are_ones_qlite_accepts() {
        // qlite takes `Local\` and then letters, digits, `-`, `_` and `.`, up to 200.
        for what in ["Ready", "Closed"] {
            let name = event_name(what, u32::MAX);
            let rest = name.strip_prefix(r"Local\Wisp").expect("a session-local name");
            assert_eq!(rest.starts_with(".Nightly"), crate::channel::NIGHTLY);
            assert!(rest.len() <= 200 && rest.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
        }
        assert_ne!(event_name("Ready", 1), event_name("Closed", 1));
        assert_ne!(event_name("Ready", 1), event_name("Ready", 2));
    }

    #[test]
    fn a_signal_can_be_set_by_name() {
        let name = event_name("Test", std::process::id());
        let signal = Signal::new(name.clone(), READY).expect("event and wait");
        unsafe {
            let event = Owned::new(OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(name)).expect("open by name"));
            SetEvent(*event).expect("set");
        }
        // Dropping waits for the callback, which posts to no window here.
        drop(signal);
    }

    #[test]
    fn a_preview_is_wisps_from_qlite_taking_it_until_it_closes() {
        let colours = Colours {
            bg: 0,
            text: 0xFFFFFF,
            accent: 0xFFFFFF,
        };
        let mut host = Host::new(HWND::default());
        if host.signals.is_none() {
            return;
        }
        let frame = rect(0, 0, 900, 640);
        // Nothing asked for: a `started` or `closed` is not Wisp's.
        assert_eq!(host.started(), None);
        assert!(!host.closed());
        // qlite opens the preview below the screens, and follows in the frame.
        let open = host.toggle(frame, colours).map(str::to_owned).expect("a spec");
        let below = parked(frame);
        assert!(below.top > frame.bottom && (below.left, below.right) == (frame.left, frame.right));
        assert!(open.starts_with(&format!("frame=0,{},900,640;", below.top)));
        assert!(host.spec().is_some_and(|spec| spec.starts_with("frame=0,0,900,640;")));
        assert!(host.showing());
        assert_eq!(host.started(), Some(frame));
        assert_eq!(host.started(), None);
        // No such window here.
        assert!(host.window().is_none());
        assert!(host.closed());
        assert!(!host.closed() && !host.showing());
        // Closed by Wisp: its `closed` is no news, the one after it is.
        host.toggle(frame, colours);
        host.started();
        host.close(false);
        assert!(!host.showing() && host.unseen() && !host.unseen());
        assert!(!host.closed());
        host.toggle(frame, colours);
        host.started();
        assert!(host.closed());
    }

    #[test]
    fn the_shape_grows_into_the_frame_and_back() {
        let (launcher, frame) = (rect(100, 100, 300, 200), rect(0, 0, 400, 300));
        let fill = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let mut shape = Shape::new(frame, fill, launcher);
        assert!(shape.animating() && !shape.arrived(false));
        // Without animations one step is the whole way.
        assert_eq!(shape.step(launcher, false), (frame, true));
        assert_eq!(shape.shown, 1.0);
        // In the frame with no preview yet: it waits, drawing nothing.
        assert!(!shape.animating() && !shape.arrived(false) && !shape.mirrored());
        shape.leave(frame);
        assert!(shape.animating());
        assert_eq!(shape.step(launcher, false), (launcher, true));
        assert_eq!(shape.shown, 0.0);
        // Turned back half-way, it fades from where it was.
        let mut shape = Shape::new(frame, fill, launcher);
        shape.shown = 0.5;
        shape.leave(rect(50, 50, 350, 250));
        let (at, _) = shape.step(launcher, true);
        assert!(shape.shown <= 0.5 && at.left >= 50 && at.right <= 350);
    }
}

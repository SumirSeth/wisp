//! A made-up dock for README captures: a few common Windows apps as pins,
//! some running, and a system tray icon. `WISP_CAPTURE_MOCK` switches it
//! on, in builds with `perf-trace` only. It reads none of this PC's windows,
//! pins or tray icons, so a capture shows nothing of the person recording it.

use std::sync::{Arc, OnceLock};

use super::bare_app;
use crate::commands::open_windows::Window;
use crate::indexer::AppEntry;
use crate::tray_host::{Icon, OwnedIcon};

pub fn on() -> bool {
    // Read once: every refresh asks.
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::util::perf::hook_on("WISP_CAPTURE_MOCK"))
}

/// Pins, as their ID in `shell:AppsFolder`, their name, and whether they run.
/// Few enough that the launcher still visibly grows out of the dock.
const PINNED: [(&str, &str, bool); 3] = [
    ("Microsoft.Windows.Explorer", "File Explorer", true),
    ("MSEdge", "Microsoft Edge", false),
    ("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", "Notepad", false),
];

/// Running apps that aren't pinned, after the divider.
const RUNNING: [(&str, &str); 2] = [
    ("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "Terminal"),
    ("Microsoft.ScreenSketch_8wekyb3d8bbwe!App", "Snipping Tool"),
];

/// Programs in System32 whose icons stand in for tray icons.
const TRAY: [(&str, &str); 1] = [("SecurityHealthSystray.exe", "Windows Security")];

pub fn pins() -> Vec<AppEntry> {
    PINNED
        .iter()
        .map(|(id, name, _)| bare_app((*id).into(), (*name).into(), None))
        .collect()
}

/// Each running app with a window that doesn't exist. `apps` is the index:
/// an unpinned app this PC lacks is left out, as it would have no icon.
pub fn running(apps: &[AppEntry]) -> Vec<(AppEntry, Window)> {
    let pinned = PINNED
        .iter()
        .filter(|(_, _, running)| *running)
        .map(|(id, name, _)| (*id, *name));
    let unpinned = RUNNING
        .iter()
        .copied()
        .filter(|(id, _)| apps.iter().any(|app| app.id.eq_ignore_ascii_case(id)));
    pinned
        .chain(unpinned)
        .enumerate()
        .map(|(index, (id, name))| {
            let window = Window {
                hwnd: 0x7f00_0000 + index as isize,
                title: String::new(),
                exe: String::new(),
            };
            (bare_app(id.into(), name.into(), None), window)
        })
        .collect()
}

pub fn tray() -> Vec<Icon> {
    use windows::Win32::UI::Shell::ExtractIconExW;
    use windows::Win32::UI::WindowsAndMessaging::HICON;
    use windows::core::PCWSTR;
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    TRAY.iter()
        .enumerate()
        .filter_map(|(index, (exe, tip))| {
            let path = format!(r"{system}\System32\{exe}");
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let mut icon = HICON::default();
            unsafe { ExtractIconExW(PCWSTR(wide.as_ptr()), 0, Some(&mut icon), None, 1) };
            (!icon.is_invalid()).then(|| Icon {
                hwnd: 0,
                uid: index as u32,
                guid: None,
                callback: 1,
                version: 4,
                state: 0,
                tip: (*tip).into(),
                image: Some(Arc::new(OwnedIcon(icon))),
                revision: 1,
                pid: 0,
                exes: vec![path.to_lowercase()],
                promoted: Some(true),
                order: Some(index),
                accepted: true,
            })
        })
        .collect()
}

/// A playing track in the media plugin's section, as `media@wisp` draws it.
pub fn media() -> Option<(crate::plugins::Id, wisp_plugin_api::DockView)> {
    use wisp_plugin_api::{Action, Art, Button, Buttons, Card, DockView, Icon, Menu, MenuItem, Text};
    let mut buttons = Buttons::default();
    for (icon, action) in [(Icon::Previous, 3), (Icon::Pause, 2), (Icon::Next, 4)] {
        buttons
            .push(Button {
                icon,
                action: Some(Action::Plugin(action)),
                scroll: None,
            })
            .ok()?;
    }
    let mut menu = Menu::default();
    menu.push(MenuItem::default()).ok()?;
    let mut view = DockView::new(Text::new("Midnight City \u{2014} M83").ok()?, buttons, menu).ok()?;
    // A dusk gradient stands in for album art.
    const SIDE: usize = 48;
    let rgb: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|i| {
            let (x, y) = ((i % SIDE) as f32 / SIDE as f32, (i / SIDE) as f32 / SIDE as f32);
            let t = (x + y) / 2.0;
            let mix = |a: f32, b: f32| (a + (b - a) * t) as u8;
            [mix(255.0, 70.0), mix(94.0, 40.0), mix(120.0, 160.0)]
        })
        .collect();
    view.card = Some(Card {
        title: Text::new("Midnight City").ok()?,
        subtitle: Some(Text::new("M83").ok()?),
        app: Some(Text::new(PINNED[1].0).ok()?),
        art: Some(Art::new(SIDE, &rgb).ok()?),
        glyph: None,
        action: Some(Action::OpenNow),
        scroll: None,
    });
    Some((crate::plugins::Id::parse("media@wisp")?, view))
}

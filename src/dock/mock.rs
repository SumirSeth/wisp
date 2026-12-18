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

/// The Focus Timer's clock in the running and finished capture states.
pub fn clock_face(state: Option<&str>) -> Option<wisp_plugin_api::ClockFace> {
    use wisp_plugin_api::{ClockFace, Text};

    match state? {
        "clock-running" => Some(ClockFace {
            text: Text::new("4:58").ok(),
            progress: Some(640),
            ..ClockFace::default()
        }),
        "clock-done" => Some(ClockFace {
            caption: Text::new("Time's up").ok(),
            attention: true,
            ..ClockFace::default()
        }),
        _ => None,
    }
}

/// A plugin Now tile, as a running companion would show it.
pub fn now_tile() -> Option<crate::plugins::TileEntry> {
    use wisp_plugin_api::{Icon, Text, Tile, TileIndex, TileState};
    let mut tile = Tile::new(Text::new("Focus Timer").ok()?);
    tile.icon = Some(Icon::Timer);
    tile.state = TileState::Value(Text::new("24:12").ok()?);
    tile.action = Some(1);
    Some(crate::plugins::TileEntry {
        plugin: crate::plugins::Id::parse("focus-timer@wisp")?,
        index: TileIndex::FIRST,
        view: tile,
    })
}

/// Launcher rows as keyword plugins would send them, for captures only.
pub fn launcher() -> Vec<crate::search::ResultItem> {
    use crate::search::{Action, Kind, ResultItem};
    let Some(plugin) = crate::plugins::Id::parse("focus-timer@wisp") else {
        return Vec::new();
    };
    let query = wisp_plugin_api::Number::MIN;
    [
        (
            "Focus Timer",
            "Focus Timer \u{00B7} Start a 25 minute timer",
            "\u{E823}",
            1,
        ),
        (
            "Focus Break",
            "Focus Timer \u{00B7} Start a 5 minute break",
            "\u{E823}",
            2,
        ),
        ("Quarterly report", "Clipboard \u{00B7} Copied text", "\u{E8C8}", 3),
        ("wisp.example", "Clipboard \u{00B7} Copied link", "\u{E71B}", 4),
    ]
    .into_iter()
    .map(|(title, subtitle, glyph, action)| {
        let mut item = ResultItem::new(Kind::Plugin, title, subtitle, Action::Plugin { plugin, query, action });
        item.glyph = Some(glyph);
        item
    })
    .collect()
}

/// A playing track in the media plugin's section, as `media@wisp` draws it.
pub fn media() -> Option<(crate::plugins::SectionKey, wisp_plugin_api::DockView)> {
    use wisp_plugin_api::{
        Action, Art, Badge, Button, Buttons, Card, DockView, HoverCard, HoverIcon, HoverRow, Icon, Menu, MenuItem, Text,
    };
    let mut buttons = Buttons::default();
    for (icon, action) in [(Icon::Previous, 3), (Icon::Pause, 2), (Icon::Next, 4)] {
        buttons
            .push(Button {
                icon,
                action: Some(Action::Plugin(action)),
                scroll: None,
                badge: None,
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
        icon: None,
        action: Some(Action::OpenNow),
        scroll: None,
    });
    let mut hover = HoverCard::new(Text::new("Now playing").ok()?);
    hover
        .push(HoverRow::Text {
            label: Text::new("Artist").ok()?,
            value: Text::new("M83").ok()?,
        })
        .ok()?;
    hover
        .push(HoverRow::Text {
            label: Text::new("Album").ok()?,
            value: Text::new("Hurry Up, We're Dreaming").ok()?,
        })
        .ok()?;
    hover
        .push(HoverRow::IconText {
            icon: HoverIcon::Timer,
            text: Text::new("3:42 left").ok()?,
        })
        .ok()?;
    hover
        .push(HoverRow::Progress {
            label: Text::new("Track").ok()?,
            fraction: 420,
        })
        .ok()?;
    view.hover = Some(hover);
    view.badge = Some(Badge::Count(3));
    Some((crate::plugins::SectionKey::parse("plugin:media@wisp/main")?, view))
}

/// A second section of the same companion, with a registered icon and menu states.
pub fn media_status() -> Option<(
    crate::plugins::SectionKey,
    wisp_plugin_api::DockView,
    [wisp_plugin_api::IconImage; 2],
)> {
    use wisp_plugin_api::{
        Action, Badge, Button, Buttons, Card, DockView, Icon, IconFormat, IconImage, Menu, MenuItem, Text,
    };
    let mut buttons = Buttons::default();
    buttons
        .push(Button {
            icon: Icon::CustomAccent(1),
            action: Some(Action::Plugin(1)),
            scroll: None,
            badge: Some(Badge::Dot),
        })
        .ok()?;
    let mut menu = Menu::default();
    menu.push(MenuItem::Item {
        label: Text::new("Repeat").ok()?,
        icon: Some(Icon::Custom(1)),
        action: Action::Plugin(1),
        checked: true,
        disabled: false,
    })
    .ok()?;
    menu.push(MenuItem::Separator).ok()?;
    menu.push(MenuItem::Item {
        label: Text::new("Shuffle").ok()?,
        icon: None,
        action: Action::Plugin(2),
        checked: false,
        disabled: true,
    })
    .ok()?;
    let mut mask = [0; 24 * 24];
    for y in 4..20 {
        for x in 3..21 {
            let height = [5, 11, 8, 15, 9, 5][(x - 3) / 3];
            if x % 3 != 2 && (y as i32 - 12).abs() * 2 < height {
                mask[y * 24 + x] = 255;
            }
        }
    }
    let mut color = [0; 24 * 24 * 4];
    for (index, pixel) in color.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((index % 24) as i32 - 12, (index / 24) as i32 - 12);
        if x * x + y * y < 110 {
            *pixel = if (x.abs() + y.abs()) < 7 {
                [249, 236, 178, 255]
            } else {
                [153, 79, 238, 255]
            };
        }
    }
    let mut view = DockView::new(Text::new("Playback controls").ok()?, buttons, menu).ok()?;
    view.card = Some(Card {
        title: Text::new("Playback").ok()?,
        subtitle: Some(Text::new("Repeat on").ok()?),
        app: None,
        art: None,
        icon: Some(Icon::Custom(2)),
        action: None,
        scroll: None,
    });
    view.badge = Some(Badge::Count(150));
    Some((
        crate::plugins::SectionKey::parse("plugin:media@wisp/status")?,
        view,
        [
            IconImage::new(24, IconFormat::Mask, &mask).ok()?,
            IconImage::new(24, IconFormat::Rgba, &color).ok()?,
        ],
    ))
}

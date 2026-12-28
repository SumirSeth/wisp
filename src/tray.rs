//! System tray icon, menu and notifications.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR};

use crate::util::copy_wide;

pub use crate::messages::WM_TRAY;
const ICON_ID: u32 = 1;

pub const CMD_OPEN: u32 = 1;
pub const CMD_RESCAN: u32 = 2;
pub const CMD_SETTINGS: u32 = 3;
pub const CMD_AUTOSTART: u32 = 4;
pub const CMD_QUIT: u32 = 5;
pub const CMD_CONFIG: u32 = 6;
pub const CMD_FLICKER_LOG: u32 = 7;

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

pub fn add(hwnd: HWND, icon: HICON, tip: &str) {
    let mut d = data(hwnd);
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = icon;
    copy_wide(&mut d.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &d);
    }
}

pub fn set_tip(hwnd: HWND, tip: &str) {
    let mut d = data(hwnd);
    d.uFlags = NIF_TIP;
    copy_wide(&mut d.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

pub fn remove(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
    }
}

thread_local! {
    static UPDATE_BALLOON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PLUGIN_BALLOON: std::cell::Cell<Option<(crate::plugins::Id, u64, u16)>> = const { std::cell::Cell::new(None) };
}

/// What a balloon click asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    None,
    Update,
    Plugin {
        plugin: crate::plugins::Id,
        generation: u64,
        action: u16,
    },
}

pub fn notify_update(hwnd: HWND, version: &str) -> bool {
    let accepted = show_balloon(
        hwnd,
        "Wisp update",
        &format!("Wisp {version} is available. Click to see what's new and update."),
        false,
    );
    UPDATE_BALLOON.set(accepted);
    accepted
}

/// Shows a plugin's notification under its own name. A click on one with an
/// action sends that action back to the plugin.
pub fn notify_plugin(hwnd: HWND, name: &str, title: &str, body: &str, action: Option<(crate::plugins::Id, u64, u16)>) {
    UPDATE_BALLOON.set(false);
    PLUGIN_BALLOON.set(action);
    let message = if title.is_empty() {
        body.to_owned()
    } else {
        format!("{title}: {body}")
    };
    show_balloon(hwnd, name, &message, false);
}

pub fn notification_click(event: u32) -> Click {
    if event == NIN_BALLOONUSERCLICK {
        if UPDATE_BALLOON.replace(false) {
            return Click::Update;
        }
        return match PLUGIN_BALLOON.take() {
            Some((plugin, generation, action)) => Click::Plugin {
                plugin,
                generation,
                action,
            },
            None => Click::None,
        };
    }
    if event == NIN_BALLOONHIDE || event == NIN_BALLOONTIMEOUT {
        UPDATE_BALLOON.set(false);
        PLUGIN_BALLOON.set(None);
    }
    Click::None
}

pub fn notify(hwnd: HWND, title: &str, message: &str, warning: bool) {
    UPDATE_BALLOON.set(false);
    show_balloon(hwnd, title, message, warning);
}

fn show_balloon(hwnd: HWND, title: &str, message: &str, warning: bool) -> bool {
    let mut d = data(hwnd);
    d.uFlags = NIF_INFO;
    d.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
    copy_wide(&mut d.szInfoTitle, title);
    copy_wide(&mut d.szInfo, message);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() }
}

/// Returns the selected command, or 0 if the user dismisses the tray menu.
pub fn show_menu(hwnd: HWND, hotkey: &str, autostart: bool) -> u32 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        let item = |flags: MENU_ITEM_FLAGS, id: u32, text: &str| {
            let _ = AppendMenuW(menu, flags, id as usize, &HSTRING::from(text));
        };
        item(MF_STRING, CMD_OPEN, &format!("Open {}\t{hotkey}", crate::channel::NAME));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MF_STRING, CMD_RESCAN, "Rescan apps");
        item(MF_STRING, CMD_SETTINGS, "Settings");
        item(MF_STRING, CMD_CONFIG, "Edit config file");
        if crate::flicker_log::ON {
            item(MF_STRING, CMD_FLICKER_LOG, "Save flicker log");
        }
        item(
            if autostart { MF_STRING | MF_CHECKED } else { MF_STRING },
            CMD_AUTOSTART,
            "Start with Windows",
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MF_STRING, CMD_QUIT, "Quit");
        let _ = SetMenuDefaultItem(menu, CMD_OPEN, 0);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Windows needs foreground ownership to close the menu on an outside click.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0 as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn a_plugin_balloon_click_names_its_action() {
        let plugin = crate::plugins::Id::parse("test@wisp").unwrap();
        notify_plugin(HWND::default(), "Test plugin", "Title", "Body", Some((plugin, 3, 7)));
        assert_eq!(
            notification_click(NIN_BALLOONUSERCLICK),
            Click::Plugin {
                plugin,
                generation: 3,
                action: 7
            }
        );
        // A click is delivered once.
        assert_eq!(notification_click(NIN_BALLOONUSERCLICK), Click::None);
        notify_plugin(HWND::default(), "Test plugin", "Title", "Body", Some((plugin, 3, 7)));
        assert_eq!(notification_click(NIN_BALLOONTIMEOUT), Click::None);
        assert_eq!(notification_click(NIN_BALLOONUSERCLICK), Click::None);
    }
}

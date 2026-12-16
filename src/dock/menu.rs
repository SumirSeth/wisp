//! The dock's native popup menus run with its state released, see `Outside`.

use windows::core::HSTRING;

use super::*;

/// App menu commands. Pin and Unpin share one, as they did before.
const MENU_PIN: usize = 1;
const MENU_CLOSE: usize = 2;
const MENU_MINIMIZE: usize = 3;
/// The app's name, which starts a new window, and its second menu.
const MENU_NEW_WINDOW: usize = 10;
const MENU_ADMIN: usize = 12;
const MENU_LOCATION: usize = 13;
const MENU_PROPERTIES: usize = 14;
const MENU_END_TASK: usize = 15;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ContextHit {
    QuickLink,
    App(usize),
    Part(logic::Part),
}

pub(super) fn context_hit(slot: Option<usize>, part: Option<logic::Part>) -> ContextHit {
    match (slot, part) {
        (Some(0), _) | (None, None) => ContextHit::QuickLink,
        (Some(index), _) => ContextHit::App(index),
        (None, Some(part)) => ContextHit::Part(part),
    }
}

/// Returns the selected command and takes ownership of the menu and its submenus.
pub(super) fn track_popup(hwnd: HWND, menu: HMENU, point: POINT, flags: TRACK_POPUP_MENU_FLAGS) -> usize {
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | flags,
            point.x,
            point.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        command.0 as usize
    }
}

/// The host draws the menu. Labels from the companion are plain text.
pub(super) fn track_plugin(hwnd: HWND, items: &[wisp_plugin_api::MenuItem]) -> Option<wisp_plugin_api::Action> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (index, item) in items.iter().enumerate() {
            let label = HSTRING::from(item.label.as_str().replace('&', "&&"));
            if AppendMenuW(menu, MF_STRING, index + 1, &label).is_err() {
                let _ = DestroyMenu(menu);
                return None;
            }
        }
        let picked = track_popup(hwnd, menu, cursor_pos().unwrap_or_default(), TPM_LEFTBUTTON);
        items.get(picked.checked_sub(1)?).map(|item| item.action)
    }
}

/// An app's menu, built and ready to open.
pub(super) struct AppMenu {
    menu: HMENU,
    id: String,
    app: AppEntry,
    windows: Vec<isize>,
    minimize_windows: Vec<isize>,
    location: Option<String>,
    ending: Option<open_windows::EndTask>,
    jump_items: Vec<jump_lists::Item>,
    new_window: Launch,
    admin: Launch,
    owner: HWND,
}

impl AppMenu {
    /// Opens the menu at the pointer and does what the user picks.
    pub(super) fn track(self, hwnd: HWND) -> Option<AfterMenu> {
        let AppMenu {
            menu,
            id,
            app,
            windows,
            minimize_windows,
            location,
            ending,
            jump_items,
            new_window,
            admin,
            owner,
        } = self;
        let command = track_popup(hwnd, menu, cursor_pos().unwrap_or_default(), TPM_LEFTBUTTON);
        match command {
            MENU_PIN => return Some(AfterMenu::TogglePin(id)),
            MENU_MINIMIZE => {
                if let Some(&preferred) = minimize_windows.last() {
                    record_window_focus(preferred);
                }
                for hwnd in minimize_windows {
                    if !open_windows::is_minimized(hwnd)
                        && let Err(error) = open_windows::minimize(hwnd)
                    {
                        eprintln!("Dock minimize: {error}");
                    }
                }
            }
            MENU_CLOSE => {
                for hwnd in windows {
                    let _ = open_windows::close(hwnd);
                }
            }
            MENU_NEW_WINDOW => new_window.run(),
            MENU_ADMIN => admin.run(),
            MENU_LOCATION => {
                if let Some(path) = &location
                    && let Err(error) = crate::launch::reveal(path)
                {
                    eprintln!("Dock open file location: {error}");
                }
            }
            MENU_PROPERTIES => {
                if let Some(path) = &location
                    && let Err(error) = crate::launch::properties(path)
                {
                    eprintln!("Dock properties: {error}");
                }
            }
            MENU_END_TASK => {
                if let Some(ending) = ending
                    && let Err(error) = ending.end()
                {
                    let hint = if error.denied {
                        " It may be running as another user or protected by Windows. Task Manager can end it."
                    } else {
                        ""
                    };
                    crate::tray::notify(
                        owner,
                        &format!("Could not end {}", app.name),
                        &format!("{}{hint}", error.message),
                        true,
                    );
                }
            }
            command => {
                if let Some(item) = command
                    .checked_sub(jump_lists::MENU_FIRST)
                    .and_then(|i| jump_items.get(i))
                    && let Err(error) = item.invoke()
                {
                    eprintln!("Dock Jump List: {error}");
                }
            }
        }
        None
    }
}

/// The notification area's chevron menu. It offers the taskbar for icons the
/// dock lacks, and Windows' settings for which icons show.
pub(super) fn chevron_track(hwnd: HWND, owner: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Show taskbar"));
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Taskbar settings"));
        let command = track_popup(hwnd, menu, cursor_pos().unwrap_or_default(), TPM_RIGHTBUTTON);
        match command {
            1 => {
                let _ = PostMessageW(Some(owner), WM_DOCK_SHOW_TASKBAR, WPARAM(0), LPARAM(0));
            }
            2 => {
                if let Err(error) = crate::launch::open("ms-settings:taskbar") {
                    eprintln!("Dock taskbar settings: {error}");
                }
            }
            _ => {}
        }
    }
}

/// Whether Windows offers End task on the taskbar: Settings > System > For
/// developers > End task. Off for most people, so the dock hides it too.
fn end_task_enabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut value = 0u32;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced\\TaskbarDeveloperSettings"),
            w!("TaskbarEndTask"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
        .is_ok()
            && value == 1
    }
}

impl State {
    pub(super) fn quick_link_menu(&mut self, mut point: POINT) -> Option<Outside> {
        let mut rect = RECT::default();
        // Ignore a right-button release outside the dock during mouse capture.
        unsafe {
            if GetClientRect(self.hwnd, &mut rect).is_err()
                || !PtInRect(&rect, point).as_bool()
                || !ClientToScreen(self.hwnd, &mut point).as_bool()
            {
                return None;
            }
        }
        self.hide_tip();
        Some(Outside::QuickLink { point, edge: self.edge })
    }

    /// Closes what the chevron's menu would cover. The menu itself runs
    /// outside, see [`chevron_track`].
    pub(super) fn chevron_menu(&mut self) -> Outside {
        self.close_flyout();
        self.hide_tip();
        self.hide_windows();
        Outside::Chevron { owner: self.owner }
    }

    /// Builds an app's menu from the state. It opens outside, see [`AppMenu::track`].
    pub(super) fn menu_plan(&mut self, index: usize) -> Option<AppMenu> {
        let item = self.item_at(index)?;
        if item.is_uac {
            return None;
        }
        let (id, path, windows) = self.app_at(index)?;
        let minimize_windows = logic::minimize_all_order(&item.z_order, window_focus_seq);
        let can_minimize = minimize_windows.iter().any(|&hwnd| !open_windows::is_minimized(hwnd));
        let app = item.app.clone();
        let pinned = self.pinned.iter().any(|pin| pin.id.eq_ignore_ascii_case(&id));
        // A Store app starts by its ID and runs from its package: it has no file
        // to show, and its windows belong to hosts such as ApplicationFrameHost.
        let packaged = path.is_none() && app.id.contains('!');
        // The file to reveal: the app's own path, else the running program's.
        let location = path
            .clone()
            .filter(|path| path.contains('\\'))
            .or_else(|| item.windows.iter().map(|w| w.exe.clone()).find(|exe| !exe.is_empty()))
            .filter(|path| {
                let lower = path.to_ascii_lowercase();
                !packaged && !lower.contains(r"\windowsapps\") && !lower.ends_with(r"\applicationframehost.exe")
            });
        let hosted = item
            .windows
            .iter()
            .any(|w| w.exe.to_ascii_lowercase().ends_with(r"\applicationframehost.exe"));
        let owners: Vec<_> = item
            .windows
            .iter()
            .map(|w| open_windows::owner(w.hwnd, window_aumid(HWND(w.hwnd as _)).as_deref()))
            .collect();
        let shell = owners.contains(&open_windows::Owner::Shell);
        let mut pids: Vec<u32> = owners
            .iter()
            .filter_map(|owner| match owner {
                open_windows::Owner::Process(pid) => Some(*pid),
                _ => None,
            })
            .collect();
        pids.sort_unstable();
        pids.dedup();
        // Held from now until the menu closes, so End task ends these
        // processes and no other that might take one of their IDs. Only
        // offered where Windows offers it on the taskbar.
        let ending = (!shell && end_task_enabled())
            .then(|| open_windows::EndTask::open(&pids))
            .filter(open_windows::EndTask::has_target);
        // Only file-backed programs can run elevated; packaged apps and shell hosts cannot.
        let elevatable = !shell
            && !hosted
            && !packaged
            && location.as_deref().is_some_and(|path| {
                let lower = path.to_ascii_lowercase();
                lower.ends_with(".exe") || lower.ends_with(".lnk")
            });
        let jumps = jump_lists::read(&id, path.as_deref(), &windows);
        {
            unsafe {
                let (menu, submenu) = match (CreatePopupMenu(), CreatePopupMenu()) {
                    (Ok(menu), Ok(submenu)) => (menu, submenu),
                    (menu, submenu) => {
                        for menu in [menu, submenu].into_iter().flatten() {
                            let _ = DestroyMenu(menu);
                        }
                        return None;
                    }
                };
                let mut jump_items = Vec::new();
                for section in jumps {
                    let header = HSTRING::from(section.title);
                    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &header);
                    for item in section.items {
                        let title = HSTRING::from(item.title.replace('&', "&&").replace(['\t', '\r', '\n'], " "));
                        let command = jump_lists::MENU_FIRST + jump_items.len();
                        if AppendMenuW(menu, MF_STRING, command, &title).is_ok() {
                            jump_items.push(item);
                        }
                    }
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                // The taskbar's order, with items that do not apply left out:
                // the app's name, pinning, minimizing, then closing.
                let name = HSTRING::from(app.name.as_str());
                // The parent owns the submenu only after a successful attach.
                if AppendMenuW(menu, MF_POPUP, submenu.0 as usize, &name).is_err() {
                    let _ = DestroyMenu(submenu);
                    let _ = DestroyMenu(menu);
                    return None;
                }
                let pin = if pinned {
                    w!("Unpin from dock")
                } else {
                    w!("Pin to dock")
                };
                let _ = AppendMenuW(menu, MF_STRING, MENU_PIN, pin);
                if can_minimize {
                    let minimize = if windows.len() > 1 {
                        w!("Minimize all windows")
                    } else {
                        w!("Minimize window")
                    };
                    let _ = AppendMenuW(menu, MF_STRING, MENU_MINIMIZE, minimize);
                }
                if !windows.is_empty() {
                    let close = if windows.len() > 1 {
                        w!("Close all windows")
                    } else {
                        w!("Close window")
                    };
                    let _ = AppendMenuW(menu, MF_STRING, MENU_CLOSE, close);
                }
                if ending.is_some() {
                    let _ = AppendMenuW(menu, MF_STRING, MENU_END_TASK, w!("End task"));
                }
                let _ = AppendMenuW(submenu, MF_STRING, MENU_NEW_WINDOW, w!("New window"));
                if elevatable {
                    let _ = AppendMenuW(submenu, MF_STRING, MENU_ADMIN, w!("Run as administrator"));
                }
                if location.is_some() {
                    let _ = AppendMenuW(submenu, MF_STRING, MENU_LOCATION, w!("Open file location"));
                    let _ = AppendMenuW(submenu, MF_STRING, MENU_PROPERTIES, w!("Properties"));
                }
                let new_window = self.launch(&app, false);
                let admin = self.launch(&app, true);
                Some(AppMenu {
                    menu,
                    id,
                    app,
                    windows,
                    minimize_windows,
                    location,
                    ending,
                    jump_items,
                    new_window,
                    admin,
                    owner: self.owner,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_link_uses_search_and_empty_space_without_stealing_other_hits() {
        assert_eq!(context_hit(Some(0), None), ContextHit::QuickLink);
        assert_eq!(context_hit(None, None), ContextHit::QuickLink);
        assert_eq!(context_hit(Some(1), None), ContextHit::App(1));
        for part in [
            logic::Part::Status,
            logic::Part::Clock,
            logic::Part::Chevron,
            logic::Part::Tray(0),
        ] {
            assert_eq!(context_hit(None, Some(part)), ContextHit::Part(part));
            assert_eq!(context_hit(Some(1), Some(part)), ContextHit::App(1));
        }
    }
}

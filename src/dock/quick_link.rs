//! The dock's native version of the Windows Quick Link menu.

use super::{logic::Edge, menu::track_popup};
use crate::commands::power::{self, Power};
use crate::launch;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HWND, POINT},
        System::{
            Power::{PlatformRoleMobile, PowerDeterminePlatformRole},
            Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW},
        },
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, PCWSTR, Result, w},
};

#[derive(Clone, Copy)]
enum Action {
    Settings(&'static str),
    SystemTool(&'static str, Option<&'static str>),
    Terminal { admin: bool },
    Power(Power),
}

use Action::{Settings, SystemTool, Terminal};

const MOBILITY_CENTER: &str = r"System32\mblctr.exe";
const TOOLS: &[(&str, Action)] = &[
    ("Installed apps", Settings("ms-settings:appsfeatures")),
    ("Mobility Center", SystemTool(MOBILITY_CENTER, None)),
    ("Power Options", Settings("ms-settings:powersleep")),
    ("Event Viewer", SystemTool(r"System32\eventvwr.exe", None)),
    ("System", Settings("ms-settings:about")),
    ("Device Manager", SystemTool(r"System32\devmgmt.msc", None)),
    ("Network Connections", Settings("ms-settings:network-status")),
    ("Disk Management", SystemTool(r"System32\diskmgmt.msc", None)),
    ("Computer Management", SystemTool(r"System32\compmgmt.msc", None)),
    ("Terminal", Terminal { admin: false }),
    ("Terminal (Admin)", Terminal { admin: true }),
];

// Explorer uses these shell targets in the WinX shortcuts.
const SHORTCUTS: &[(&str, Action)] = &[
    ("Task Manager", SystemTool(r"System32\taskmgr.exe", Some("/0"))),
    ("Settings", Settings("ms-settings:")),
    (
        "File Explorer",
        explorer("shell:::{52205fd8-5dfb-447d-801a-d0b52f2e83e1}"),
    ),
    ("Search", explorer("shell:::{2559a1f8-21d7-11d4-bdaf-00c04f60b9f0}")),
    ("Run", explorer("shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}")),
];

const fn explorer(target: &'static str) -> Action {
    SystemTool("explorer.exe", Some(target))
}

impl Action {
    fn run(self) -> std::result::Result<(), String> {
        let result = match self {
            Settings(uri) => launch::open(uri),
            SystemTool(path, args) => launch::execute(&launch::system_tool(path), args, false),
            Terminal { admin } => terminal(admin),
            Action::Power(power) => return power::run(power),
        };
        result.or_else(|error| {
            if launch::is_cancelled(&error) {
                Ok(())
            } else {
                Err(error.message())
            }
        })
    }
}

fn terminal(admin: bool) -> Result<()> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let alias = std::path::PathBuf::from(local).join(r"Microsoft\WindowsApps\wt.exe");
        if let Some(alias) = alias.to_str() {
            match launch::execute(alias, None, admin) {
                Err(error)
                    if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                        .iter()
                        .any(|code| error.code() == code.to_hresult()) => {}
                result => return result,
            }
        }
    }
    launch::execute(
        &launch::system_tool(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        None,
        admin,
    )
}

fn has_mobility_center() -> bool {
    (unsafe { PowerDeterminePlatformRole() }) == PlatformRoleMobile
        && std::path::Path::new(&launch::system_tool(MOBILITY_CENTER)).is_file()
        && ![HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().any(|key| {
            registry_flag(
                key,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\MobilityCenter"),
                w!("NoMobilityCenter"),
            ) == Some(true)
        })
}

/// Explorer's policy takes precedence over the Power Options checkbox.
fn show_power_option(name: PCWSTR) -> bool {
    registry_flag(
        HKEY_LOCAL_MACHINE,
        w!("Software\\Policies\\Microsoft\\Windows\\Explorer"),
        name,
    )
    .or_else(|| {
        registry_flag(
            HKEY_LOCAL_MACHINE,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FlyoutMenuSettings"),
            name,
        )
    })
    .unwrap_or(true)
}

fn registry_flag(key: HKEY, path: PCWSTR, name: PCWSTR) -> Option<bool> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    unsafe {
        RegGetValueW(
            key,
            path,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    Some(value != 0)
}

fn alignment(edge: Edge) -> TRACK_POPUP_MENU_FLAGS {
    match edge {
        Edge::Bottom => TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        Edge::Left => TPM_LEFTALIGN | TPM_TOPALIGN,
        Edge::Right => TPM_RIGHTALIGN | TPM_TOPALIGN,
    }
}

pub(super) fn track(hwnd: HWND, point: POINT, edge: Edge) {
    let result = (|| -> std::result::Result<(), String> {
        let menu = unsafe { CreatePopupMenu() }.map_err(|error| error.message())?;
        let mut actions = Vec::new();
        if let Err(error) = populate(menu, &mut actions) {
            let _ = unsafe { DestroyMenu(menu) };
            return Err(error.message());
        }
        let command = track_popup(hwnd, menu, point, alignment(edge) | TPM_RIGHTBUTTON);
        if let Some(action) = command.checked_sub(1).and_then(|index| actions.get(index)) {
            action.run()?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!("Dock Quick Link menu: {error}");
    }
}

fn populate(menu: HMENU, actions: &mut Vec<Action>) -> Result<()> {
    let mobility = has_mobility_center();
    for &(label, action) in TOOLS {
        if mobility || !matches!(action, SystemTool(MOBILITY_CENTER, _)) {
            append(menu, actions, label, action)?;
        }
    }
    unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, None)? };
    for &(label, action) in SHORTCUTS {
        append(menu, actions, label, action)?;
    }
    unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, None)? };

    let submenu = unsafe { CreatePopupMenu()? };
    if let Err(error) = unsafe { AppendMenuW(menu, MF_POPUP, submenu.0 as usize, w!("Shut down or sign out")) } {
        let _ = unsafe { DestroyMenu(submenu) };
        return Err(error);
    }
    for (power, available) in [
        (Power::SignOut, true),
        (
            Power::Sleep,
            show_power_option(w!("ShowSleepOption")) && power::can_sleep(),
        ),
        (
            Power::Hibernate,
            show_power_option(w!("ShowHibernateOption")) && power::can_hibernate(),
        ),
        (Power::ShutDown, true),
        (Power::Restart, true),
    ] {
        if available {
            append(submenu, actions, power.title(), Action::Power(power))?;
        }
    }
    append(
        menu,
        actions,
        "Desktop",
        explorer("shell:::{3080f90d-d7ad-11d9-bd98-0000947b0257}"),
    )
}

fn append(menu: HMENU, actions: &mut Vec<Action>, label: &str, action: Action) -> Result<()> {
    unsafe { AppendMenuW(menu, MF_STRING, actions.len() + 1, &HSTRING::from(label))? };
    actions.push(action);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_opens_inward_from_every_dock_edge() {
        assert_eq!(alignment(Edge::Bottom), TPM_LEFTALIGN | TPM_BOTTOMALIGN);
        assert_eq!(alignment(Edge::Left), TPM_LEFTALIGN | TPM_TOPALIGN);
        assert_eq!(alignment(Edge::Right), TPM_RIGHTALIGN | TPM_TOPALIGN);
    }
}

//! Parses shortcuts such as `"Alt+Space"` into `RegisterHotKey` arguments.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub vk: u32,
}

pub fn parse(spec: &str) -> Result<Hotkey, String> {
    let mut modifiers = MOD_NOREPEAT;
    let mut vk = None;
    for part in spec.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "alt" => modifiers |= MOD_ALT,
            "ctrl" | "control" => modifiers |= MOD_CONTROL,
            "shift" => modifiers |= MOD_SHIFT,
            "win" | "super" | "meta" => modifiers |= MOD_WIN,
            key => {
                if vk.is_some() {
                    return Err(format!("shortcut \"{spec}\" has more than one non-modifier key"));
                }
                vk = Some(key_code(key).ok_or_else(|| format!("unknown key \"{part}\" in shortcut \"{spec}\""))?);
            }
        }
    }
    let vk = vk.ok_or_else(|| format!("shortcut \"{spec}\" has no non-modifier key"))?;
    Ok(Hotkey { modifiers, vk })
}

/// Why the dock lock shortcut `dock` can't be used, if it can't. The
/// launcher's shortcut `launcher` always wins, even while the Win key stands in
/// for it, so it is there when the Win key is turned off. With Win+number on,
/// those keys open dock apps before a shortcut sees them.
pub fn dock_clash(dock: &str, launcher: &str, win_number_keys: bool) -> Option<String> {
    let wanted = parse(dock).ok()?;
    let dock = dock.trim();
    if parse(launcher).is_ok_and(|launcher| launcher == wanted) {
        return Some(format!("{dock} is already the launcher shortcut. Choose another."));
    }
    if win_number_keys && opens_dock_app(&wanted) {
        return Some(format!(
            "{dock} opens a dock app while Win+number is on. Choose another."
        ));
    }
    None
}

/// Win with a top-row digit, and Shift or nothing else, as Win+number takes it.
pub(crate) fn opens_dock_app(hotkey: &Hotkey) -> bool {
    hotkey.modifiers.contains(MOD_WIN)
        && !hotkey.modifiers.contains(MOD_CONTROL)
        && !hotkey.modifiers.contains(MOD_ALT)
        && (0x30..=0x39).contains(&hotkey.vk)
}

fn key_code(key: &str) -> Option<u32> {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphanumeric() {
            return Some(c.to_ascii_uppercase() as u32);
        }
        let vk = match c {
            '`' => VK_OEM_3,
            '-' => VK_OEM_MINUS,
            '=' => VK_OEM_PLUS,
            '[' => VK_OEM_4,
            ']' => VK_OEM_6,
            '\\' => VK_OEM_5,
            ';' => VK_OEM_1,
            '\'' => VK_OEM_7,
            ',' => VK_OEM_COMMA,
            '.' => VK_OEM_PERIOD,
            '/' => VK_OEM_2,
            _ => return None,
        };
        return Some(vk.0 as u32);
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then(|| (VK_F1.0 + n - 1) as u32);
    }
    let vk = match key {
        "space" => VK_SPACE,
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => VK_ESCAPE,
        "backquote" | "tilde" => VK_OEM_3,
        "insert" => VK_INSERT,
        "delete" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        _ => return None,
    };
    Some(vk.0 as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_shortcut_yields_to_the_launcher_and_win_number() {
        assert!(dock_clash("Alt+Space", "alt+space", false).is_some());
        assert!(dock_clash("Ctrl+Alt+D", "Alt+Space", true).is_none());
        assert!(dock_clash("Win+3", "Alt+Space", true).is_some());
        assert!(dock_clash("Win+Shift+0", "Alt+Space", true).is_some());
        assert!(dock_clash("Win+3", "Alt+Space", false).is_none());
        assert!(dock_clash("Win+Ctrl+3", "Alt+Space", true).is_none());
        assert!(dock_clash("Win+Alt+3", "Alt+Space", true).is_none());
        assert!(dock_clash("Win+F3", "Alt+Space", true).is_none());
        // Nothing to clash with: empty or unparsable shortcuts are checked elsewhere.
        assert!(dock_clash("", "Alt+Space", true).is_none());
        assert!(dock_clash("Ctrl", "Ctrl", true).is_none());
    }

    #[test]
    fn parses_shortcuts_and_rejects_invalid_keys() {
        let hk = parse("Alt+Space").unwrap();
        assert_eq!(hk.modifiers, MOD_ALT | MOD_NOREPEAT);
        assert_eq!(hk.vk, VK_SPACE.0 as u32);

        let hk = parse("ctrl + shift + k").unwrap();
        assert_eq!(hk.modifiers, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(hk.vk, 'K' as u32);

        assert_eq!(parse("Win+F12").unwrap().vk, VK_F12.0 as u32);
        assert!(parse("Alt").is_err());
        assert!(parse("Alt+Foo").is_err());
        assert!(parse("A+B").is_err());
    }
}

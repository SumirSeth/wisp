//! Windows' own shortcuts, sent as key presses. Wisp's Win key hook ignores
//! injected keys, so they reach Explorer as if typed.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_DOWN, VK_LEFT, VK_LWIN, VK_RIGHT, VK_RWIN, VK_UP, VK_X,
};

/// Opens Windows' Quick Link menu, the one Win+X or a right-click on Start
/// opens. Explorer puts it where its Start button is, even while the taskbar
/// is hidden.
pub fn quick_link_menu() {
    if let Err(error) = press(&[VK_LWIN, VK_X]) {
        eprintln!("Dock Quick Link menu: {error}");
    }
}

/// Presses `keys` in order and releases them in reverse. Fails while an
/// elevated window has the focus, since Windows blocks the keys then.
pub fn press(keys: &[VIRTUAL_KEY]) -> windows::core::Result<()> {
    let inputs = chord(keys);
    if unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) } != inputs.len() as u32 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

fn chord(keys: &[VIRTUAL_KEY]) -> Vec<INPUT> {
    let down = keys.iter().map(|&vk| input(vk, false));
    let up = keys.iter().rev().map(|&vk| input(vk, true));
    down.chain(up).collect()
}

fn input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { Default::default() };
    // The Windows and arrow keys are extended keys.
    if [VK_LWIN, VK_RWIN, VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN].contains(&vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{KEYBD_EVENT_FLAGS, VK_LCONTROL};

    fn keys(inputs: &[INPUT]) -> Vec<(VIRTUAL_KEY, KEYBD_EVENT_FLAGS)> {
        inputs
            .iter()
            .map(|input| {
                assert_eq!(input.r#type, INPUT_KEYBOARD);
                let ki = unsafe { input.Anonymous.ki };
                (ki.wVk, ki.dwFlags)
            })
            .collect()
    }

    #[test]
    fn a_chord_presses_in_order_and_releases_in_reverse() {
        let none = KEYBD_EVENT_FLAGS::default();
        let ext = KEYEVENTF_EXTENDEDKEY;
        let up = KEYEVENTF_KEYUP;
        assert_eq!(
            keys(&chord(&[VK_LWIN, VK_X])),
            [(VK_LWIN, ext), (VK_X, none), (VK_X, up), (VK_LWIN, ext | up)]
        );
        assert_eq!(
            keys(&chord(&[VK_LCONTROL, VK_LWIN, VK_RIGHT])),
            [
                (VK_LCONTROL, none),
                (VK_LWIN, ext),
                (VK_RIGHT, ext),
                (VK_RIGHT, ext | up),
                (VK_LWIN, ext | up),
                (VK_LCONTROL, up),
            ]
        );
    }
}

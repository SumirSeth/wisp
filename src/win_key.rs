//! Opt-in Windows-key taps and dock shortcuts. Hooks run on their own thread.
//!
//! Elevated foreground apps can block the hook or SendInput through UIPI;
//! Windows handles its shortcuts as usual. Always forward both Win-key edges.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

use crate::messages::WM_DOCK_NUMBER;

/// Published by the dock on the UI thread. Zero means there are no eligible slots.
pub(crate) static DOCK_SLOTS: AtomicUsize = AtomicUsize::new(0);

/// All physical keys participate, including modifiers held before Win-down.
/// Two overlapping Win keys cancel the tap until both have been released.
#[derive(Clone, Copy, Default)]
struct Tap {
    held: [u64; 4],
    candidate: Option<u32>,
}

impl Tap {
    fn held(&self, vk: u32) -> bool {
        self.held[vk as usize / 64] & (1 << (vk % 64)) != 0
    }

    fn either_held(&self, left: VIRTUAL_KEY, right: VIRTUAL_KEY) -> bool {
        self.held(left.0.into()) || self.held(right.0.into())
    }

    /// Forgets held keys that Windows no longer reports down. A hook can miss
    /// a key-up, for example while another desktop has the input, and a stale
    /// hold would otherwise block every later Win tap. `pending` is a key
    /// already held here that Windows has not reported down yet.
    fn clear_released(&mut self, pending: Option<u32>, mut async_down: impl FnMut(u32) -> bool) {
        let held = self.held;
        for (slot, mut bits) in held.into_iter().enumerate() {
            while bits != 0 {
                let vk = (slot * 64 + bits.trailing_zeros() as usize) as u32;
                if Some(vk) != pending && !async_down(vk) {
                    self.key(vk, false, false);
                }
                bits &= bits - 1;
            }
        }
    }

    fn key(&mut self, vk: u32, down: bool, injected: bool) -> bool {
        if injected || vk >= 256 {
            return false;
        }
        let slot = vk as usize / 64;
        let bit = 1 << (vk % 64);
        let was_down = self.held[slot] & bit != 0;
        let win = is_win(vk);
        if down {
            if !was_down {
                self.candidate = if win && self.held == [0; 4] { Some(vk) } else { None };
                self.held[slot] |= bit;
            }
            false
        } else {
            self.held[slot] &= !bit;
            let tap = was_down && self.candidate == Some(vk);
            if win {
                self.candidate = None;
            }
            tap
        }
    }

    fn click(&mut self) {
        self.candidate = None;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum KeyAction {
    Pass,
    Tap,
    Slot { number: usize, new_instance: bool },
    Swallow,
}

#[derive(Clone, Copy, Default)]
struct Keys {
    tap: Tap,
    use_tap: bool,
    use_numbers: bool,
    swallowed: u16,
}

impl Keys {
    fn key(
        &mut self,
        vk: u32,
        down: bool,
        injected: bool,
        slots: impl FnOnce() -> usize,
        mut async_down: impl FnMut(u32) -> bool,
    ) -> KeyAction {
        if injected {
            return KeyAction::Pass;
        }
        if self.use_tap && down && is_win(vk) {
            // The hook runs before this Win-down updates async state. The
            // previous state distinguishes a stale hold from an auto-repeat,
            // for this Win key too.
            self.tap.clear_released(None, &mut async_down);
        }
        let digit = self.use_numbers.then(|| digit_slot(vk)).flatten();
        let was_down = digit.is_some() && self.tap.held(vk);
        let tap = self.tap.key(vk, down, false);
        if let Some(number) = digit {
            let bit = 1 << (number - 1);
            if self.swallowed & bit != 0 {
                if !down {
                    self.swallowed &= !bit;
                }
                return KeyAction::Swallow;
            }
            if !down || was_down || !self.tap.either_held(VK_LWIN, VK_RWIN) || number > slots() {
                return KeyAction::Pass;
            }
            // The pending event is a digit, so prior modifier events have
            // already updated async state if Windows accepted them.
            self.tap.clear_released(Some(vk), async_down);
            if self.tap.either_held(VK_LWIN, VK_RWIN)
                && !self.tap.either_held(VK_LCONTROL, VK_RCONTROL)
                && !self.tap.either_held(VK_LMENU, VK_RMENU)
            {
                self.swallowed |= bit;
                return KeyAction::Slot {
                    number,
                    new_instance: self.tap.either_held(VK_LSHIFT, VK_RSHIFT),
                };
            }
        }
        if self.use_tap && tap {
            KeyAction::Tap
        } else {
            KeyAction::Pass
        }
    }
}

fn is_win(vk: u32) -> bool {
    vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32
}

fn digit_slot(vk: u32) -> Option<usize> {
    match vk {
        0x30 => Some(10),
        0x31..=0x39 => Some((vk - 0x30) as usize),
        _ => None,
    }
}

thread_local! {
    static KEYS: Cell<Keys> = Cell::new(Keys::default());
    static TARGET: Cell<(HWND, u32)> = const { Cell::new((HWND(std::ptr::null_mut()), 0)) };
}

/// Owns the hook thread; dropping it on reload removes all input monitoring.
///
/// The hooks get their own thread and message loop. Every key press and mouse
/// event system-wide waits for this thread, so it must never be busy drawing
/// or loading like the launcher's thread, or the pointer would stutter and
/// Windows would drop the hook after it exceeds `LowLevelHooksTimeout`.
pub struct Hook {
    thread: u32,
    handle: Option<std::thread::JoinHandle<()>>,
    pub options: (bool, bool),
}

impl Hook {
    pub fn install(hwnd: HWND, message: u32, options: (bool, bool)) -> Result<Self> {
        let (use_tap, use_numbers) = options;
        let target = hwnd.0 as isize;
        let (ready, started) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("win-key".into())
            .spawn(move || unsafe {
                let installed = (|| -> Result<(HHOOK, HHOOK)> {
                    let module = GetModuleHandleW(None)?;
                    let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(module.into()), 0)?;
                    if !use_tap {
                        return Ok((keyboard, HHOOK::default()));
                    }
                    match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0) {
                        Ok(mouse) => Ok((keyboard, mouse)),
                        Err(error) => {
                            let _ = UnhookWindowsHookEx(keyboard);
                            Err(error)
                        }
                    }
                })();
                let (keyboard, mouse) = match installed {
                    Ok(hooks) => hooks,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                // Seed held keys when enabling midway through a chord.
                let mut tap = Tap::default();
                for vk in 8..256 {
                    // Low-level events identify the left/right modifier, not its
                    // generic alias. Mouse buttons are excluded from this range.
                    if !matches!(vk, 0x10..=0x12) && GetAsyncKeyState(vk) < 0 {
                        tap.key(vk as u32, true, false);
                    }
                }
                tap.candidate = None;
                KEYS.with(|state| {
                    state.set(Keys {
                        tap,
                        use_tap,
                        use_numbers,
                        swallowed: 0,
                    });
                });
                TARGET.with(|t| t.set((HWND(target as _), message)));
                let _ = ready.send(Ok(windows::Win32::System::Threading::GetCurrentThreadId()));
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(keyboard);
                if !mouse.is_invalid() {
                    let _ = UnhookWindowsHookEx(mouse);
                }
            })
            .map_err(|error| windows::core::Error::new(windows::core::HRESULT(-1), error.to_string()))?;
        match started.recv() {
            Ok(Ok(thread)) => Ok(Self {
                thread,
                handle: Some(handle),
                options,
            }),
            Ok(Err(error)) => {
                let _ = handle.join();
                Err(error)
            }
            Err(_) => {
                let _ = handle.join();
                Err(windows::core::Error::new(
                    windows::core::HRESULT(-1),
                    "The Win key hook stopped.",
                ))
            }
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = wparam.0 as u32;
        if matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP) {
            let action = KEYS.with(|state| {
                let mut keys = state.get();
                let action = keys.key(
                    event.vkCode,
                    matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN),
                    event.flags.contains(LLKHF_INJECTED),
                    || DOCK_SLOTS.load(Ordering::Relaxed),
                    |vk| unsafe { GetAsyncKeyState(vk as i32) < 0 },
                );
                state.set(keys);
                action
            });
            match action {
                KeyAction::Tap if mask_start() => {
                    TARGET.with(|target| {
                        let (hwnd, message) = target.get();
                        let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) };
                    });
                }
                KeyAction::Slot { number, new_instance } => {
                    let posted = TARGET.with(|target| unsafe {
                        PostMessageW(
                            Some(target.get().0),
                            WM_DOCK_NUMBER,
                            WPARAM(number),
                            LPARAM(isize::from(new_instance)),
                        )
                    });
                    if posted.is_ok() {
                        mask_start();
                        return LRESULT(1);
                    }
                    KEYS.with(|state| {
                        let mut keys = state.get();
                        keys.swallowed &= !(1 << (number - 1));
                        state.set(keys);
                    });
                }
                KeyAction::Swallow => return LRESULT(1),
                _ => {}
            }
        }
    }
    // Injected chords from the dock (dock/keys.rs), such as Ctrl+Win+Arrow and
    // Win+X, pass through unchanged and never change Tap, including their
    // Win-down and Win-up events.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// A swallowed digit is invisible to Explorer. Send an unassigned key pair
/// while Win is down so the next Win-up does not open Start.
fn mask_start() -> bool {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0xE8),
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [key(Default::default()), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == 2 }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
        )
    {
        let event = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if event.flags & LLMHF_INJECTED == 0 {
            KEYS.with(|state| {
                let mut keys = state.get();
                keys.tap.click();
                state.set(keys);
            });
        }
    }
    // Preserve Win+click and Win+wheel. Pointer movement alone allows a tap.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: u32 = VK_LWIN.0 as u32;
    const R: u32 = VK_RWIN.0 as u32;
    const E: u32 = b'E' as u32;

    fn chord(keys: &mut Keys, vk: u32, down: bool, slots: usize) -> KeyAction {
        keys.key(vk, down, false, || slots, |_| true)
    }

    fn number_keys() -> Keys {
        Keys {
            use_numbers: true,
            use_tap: true,
            ..Keys::default()
        }
    }

    #[test]
    fn number_keys_map_top_row_digits_to_one_through_ten() {
        for (number, digit) in (1..=10).zip(b"1234567890") {
            let mut keys = number_keys();
            assert_eq!(chord(&mut keys, R, true, 10), KeyAction::Pass);
            assert_eq!(
                chord(&mut keys, (*digit).into(), true, 10),
                KeyAction::Slot {
                    number,
                    new_instance: false,
                }
            );
        }
        assert_eq!(digit_slot(VK_NUMPAD1.0.into()), None);
    }

    #[test]
    fn injected_win_release_is_ignored_but_the_next_digit_clears_the_stale_hold() {
        let mut keys = number_keys();
        chord(&mut keys, L, true, 1);
        assert_eq!(keys.key(L, false, true, || 1, |_| unreachable!()), KeyAction::Pass);
        assert!(keys.tap.held(L));

        assert_eq!(keys.key(0x31, true, false, || 1, |_| false), KeyAction::Pass);
        assert!(!keys.tap.held(L));
        assert_eq!(chord(&mut keys, 0x31, false, 1), KeyAction::Pass);
        assert_eq!(chord(&mut keys, L, true, 1), KeyAction::Pass);
        assert_eq!(chord(&mut keys, L, false, 1), KeyAction::Tap);
    }

    #[test]
    fn a_fresh_win_down_can_start_a_tap_after_a_missed_modifier_release() {
        for stale in [L, R, VK_LCONTROL.0.into()] {
            let mut keys = number_keys();
            chord(&mut keys, stale, true, 1);
            assert_eq!(keys.key(L, true, false, || 1, |_| false), KeyAction::Pass);
            assert_eq!(chord(&mut keys, L, false, 1), KeyAction::Tap);
        }
    }

    #[test]
    fn a_missed_release_of_any_key_does_not_block_the_next_tap() {
        let mut keys = number_keys();
        chord(&mut keys, E, true, 1);
        chord(&mut keys, L, true, 1);
        assert_eq!(chord(&mut keys, L, false, 1), KeyAction::Pass);
        // E's key-up was missed, but Windows no longer reports it down.
        assert_eq!(keys.key(L, true, false, || 1, |vk| vk != E), KeyAction::Pass);
        assert_eq!(keys.key(L, false, false, || 1, |_| true), KeyAction::Tap);
    }

    #[test]
    fn a_missed_release_of_win_itself_does_not_block_the_next_tap() {
        let mut keys = number_keys();
        // A shortcut, with Win's key-up lost to another desktop.
        chord(&mut keys, L, true, 1);
        chord(&mut keys, E, true, 1);
        chord(&mut keys, E, false, 1);
        assert_eq!(keys.key(L, true, false, || 1, |_| false), KeyAction::Pass);
        assert_eq!(keys.key(L, false, false, || 1, |_| true), KeyAction::Tap);
    }

    #[test]
    fn the_digit_being_handled_stays_held_for_its_auto_repeat() {
        let mut keys = number_keys();
        chord(&mut keys, L, true, 1);
        chord(&mut keys, VK_LCONTROL.0.into(), true, 1);
        // The hook runs before Windows reports the pending digit as down.
        assert_eq!(keys.key(0x31, true, false, || 1, |vk| vk != 0x31), KeyAction::Pass);
        assert!(keys.tap.held(0x31));
        chord(&mut keys, VK_LCONTROL.0.into(), false, 1);
        // The auto-repeat belongs to the same press, so it opens nothing new.
        assert_eq!(chord(&mut keys, 0x31, true, 1), KeyAction::Pass);
    }

    #[test]
    fn a_held_win_still_opens_a_slot_after_other_modifiers_are_released() {
        let mut keys = number_keys();
        for vk in [L, R, VK_LCONTROL.0.into(), VK_RMENU.0.into(), VK_LSHIFT.0.into()] {
            chord(&mut keys, vk, true, 1);
        }
        assert_eq!(
            keys.key(0x31, true, false, || 1, |vk| vk == R),
            KeyAction::Slot {
                number: 1,
                new_instance: false,
            }
        );
        assert!(!keys.tap.held(L));
        assert!(keys.tap.held(R));
    }

    #[test]
    fn shift_starts_an_instance_and_ctrl_or_alt_passes_through() {
        for shift in [VK_LSHIFT, VK_RSHIFT] {
            let mut keys = number_keys();
            chord(&mut keys, L, true, 1);
            chord(&mut keys, shift.0.into(), true, 1);
            assert_eq!(
                chord(&mut keys, 0x31, true, 1),
                KeyAction::Slot {
                    number: 1,
                    new_instance: true,
                }
            );
        }
        for modifier in [VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU] {
            let mut keys = number_keys();
            chord(&mut keys, modifier.0.into(), true, 1);
            chord(&mut keys, L, true, 1);
            chord(&mut keys, VK_LSHIFT.0.into(), true, 1);
            assert_eq!(chord(&mut keys, 0x31, true, 1), KeyAction::Pass);
            assert_eq!(chord(&mut keys, 0x31, false, 1), KeyAction::Pass);
            assert_eq!(chord(&mut keys, L, false, 1), KeyAction::Pass);
        }
    }

    #[test]
    fn consumed_number_repeats_and_release_stay_swallowed_without_a_tap() {
        let mut keys = number_keys();
        chord(&mut keys, L, true, 1);
        assert!(matches!(chord(&mut keys, 0x31, true, 1), KeyAction::Slot { .. }));
        assert_eq!(chord(&mut keys, 0x31, true, 1), KeyAction::Swallow);
        assert_eq!(keys.key(0x31, false, true, || 1, |_| unreachable!()), KeyAction::Pass);
        assert_eq!(chord(&mut keys, L, false, 1), KeyAction::Pass);
        assert_eq!(chord(&mut keys, 0x31, true, 0), KeyAction::Swallow);
        assert_eq!(chord(&mut keys, 0x31, false, 0), KeyAction::Swallow);
        assert_eq!(chord(&mut keys, 0x31, true, 1), KeyAction::Pass);
    }

    #[test]
    fn passed_number_never_becomes_a_shortcut_on_repeat() {
        let mut keys = number_keys();
        chord(&mut keys, L, true, 0);
        assert_eq!(keys.key(0x31, true, true, || 1, |_| unreachable!()), KeyAction::Pass);
        assert_eq!(chord(&mut keys, 0x31, true, 0), KeyAction::Pass);
        assert_eq!(chord(&mut keys, 0x31, true, 1), KeyAction::Pass);
        assert_eq!(chord(&mut keys, 0x31, false, 1), KeyAction::Pass);
        assert_eq!(chord(&mut keys, L, false, 1), KeyAction::Pass);
        keys.use_numbers = false;
        chord(&mut keys, L, true, 1);
        assert_eq!(chord(&mut keys, 0x31, true, 1), KeyAction::Pass);
    }

    fn sequence(events: &[(u32, bool, bool)], expected: &[usize]) {
        let mut tap = Tap::default();
        let taps: Vec<_> = events
            .iter()
            .enumerate()
            .filter_map(|(i, &(vk, down, injected))| tap.key(vk, down, injected).then_some(i))
            .collect();
        assert_eq!(taps, expected);
    }

    #[test]
    fn lone_and_repeated_taps_on_either_side() {
        sequence(
            &[
                (L, true, false),
                (L, false, false),
                (R, true, false),
                (R, false, false),
                (L, true, false),
                (L, false, false),
            ],
            &[1, 3, 5],
        );
    }

    #[test]
    fn chords_cancel_even_after_other_key_released() {
        sequence(
            &[(L, true, false), (E, true, false), (E, false, false), (L, false, false)],
            &[],
        );
        sequence(
            &[(L, true, false), (E, true, false), (L, false, false), (E, false, false)],
            &[],
        );
        sequence(
            &[(E, true, false), (L, true, false), (E, false, false), (L, false, false)],
            &[],
        );
    }

    #[test]
    fn overlapping_win_keys_cancel_both_taps() {
        for (a, b) in [(L, R), (R, L)] {
            sequence(
                &[
                    (a, true, false),
                    (b, true, false),
                    (a, false, false),
                    (b, false, false),
                    (a, true, false),
                    (a, false, false),
                ],
                &[5],
            );
        }
    }

    #[test]
    fn win_auto_repeat_toggles_once() {
        sequence(
            &[
                (L, true, false),
                (L, true, false),
                (L, true, false),
                (L, false, false),
                (L, false, false),
            ],
            &[3],
        );
    }

    #[test]
    fn injected_events_do_not_start_cancel_or_complete_taps() {
        sequence(
            &[(L, true, true), (E, true, true), (E, false, true), (L, false, true)],
            &[],
        );
        sequence(
            &[
                (L, true, false),
                (E, true, true),
                (E, false, true),
                (L, false, true),
                (L, false, false),
            ],
            &[4],
        );
        // The dock injects Ctrl+Win+Arrow, all of which must be ignored.
        sequence(
            &[
                (0xA2, true, true),
                (L, true, true),
                (0x27, true, true),
                (0x27, false, true),
                (L, false, true),
                (0xA2, false, true),
            ],
            &[],
        );
    }

    #[test]
    fn mouse_click_cancels_until_next_tap() {
        let mut tap = Tap::default();
        assert!(!tap.key(L, true, false));
        tap.click();
        assert!(!tap.key(L, false, false));
        assert!(!tap.key(L, true, false));
        assert!(tap.key(L, false, false));
    }
}

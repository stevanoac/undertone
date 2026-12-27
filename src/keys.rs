//! Watches the keyboard for the shortcut, and lets the user pick a new one.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, KBDLLHOOKSTRUCT, SetWindowsHookExW, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

use crate::mic::Key;
use crate::{Result, settings, window};

static TO_MIC: OnceLock<Sender<Key>> = OnceLock::new();
static TALKING: AtomicBool = AtomicBool::new(false);

const CTRL_ALT_WIN: [u8; 6] =
    [VK_LCONTROL as u8, VK_RCONTROL as u8, VK_LMENU as u8, VK_RMENU as u8, VK_LWIN as u8, VK_RWIN as u8];
/// Marks the keys we send ourselves. Others that are sent by software count, because that is
/// how extra mouse buttons work.
const OURS: usize = 0x5350_4b21;
const SHIFT: [u8; 2] = [VK_LSHIFT as u8, VK_RSHIFT as u8];

pub fn talking() -> bool {
    TALKING.load(Ordering::Relaxed)
}

pub fn set_talking(on: bool) {
    if TALKING.swap(on, Ordering::Relaxed) != on
        && let Some(mic) = TO_MIC.get()
    {
        let _ = mic.send(if on { Key::Down } else { Key::Up });
    }
}

/// Starts watching. Windows calls the hook through this thread's message loop.
pub fn watch(mic: Sender<Key>) -> Result<()> {
    let _ = TO_MIC.set(mic);
    configure();
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), std::ptr::null_mut(), 0) };
    if hook.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

/// Takes over the shortcut from the settings.
pub fn configure() {
    let settings = settings::get();
    WATCHER.with_borrow_mut(|w| {
        w.chord = settings.shortcut;
        w.toggle = settings.toggle;
        w.active = false;
    });
    set_talking(false);
}

/// The next keys pressed together go to the settings window, and nowhere else.
pub fn start_capture() {
    set_talking(false);
    WATCHER.with_borrow_mut(|w| w.capture = Some(Vec::new()));
}

/// Whether there was a capture to stop.
pub fn stop_capture() -> bool {
    WATCHER.with_borrow_mut(|w| w.capture.take()).is_some()
}

thread_local! {
    static WATCHER: RefCell<Watcher> = RefCell::default();
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let event = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
    if code >= 0 && event.dwExtraInfo != OURS {
        let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let is_down = |key: u8| unsafe { GetAsyncKeyState(key as i32) } < 0;
        let (hide, action, combination) = WATCHER.with_borrow_mut(|w| {
            let (hide, action) = w.key(event.vkCode as u8, down, is_down);
            (hide, action, w.chord.len() > 1)
        });
        match action {
            Some(Action::Start | Action::Flip) if combination => {
                // Otherwise letting go of Alt or Win would open a menu.
                tap_unused_key();
                set_talking(action == Some(Action::Start) || !talking());
            }
            Some(Action::Start) => set_talking(true),
            Some(Action::Flip) => set_talking(!talking()),
            Some(Action::Stop) => set_talking(false),
            Some(Action::Captured(keys)) => window::captured(&keys),
            None => {}
        }
        // Hidden from other apps, or the paste would turn into other shortcuts.
        if hide {
            return 1;
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

pub fn key_input(key: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: key, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: OURS },
        },
    }
}

fn tap_unused_key() {
    // 0xE8 is assigned to nothing.
    let inputs = [key_input(0xe8, 0), key_input(0xe8, KEYEVENTF_KEYUP)];
    unsafe { SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}

/// Ctrl, Shift, Alt and Win keys that are down right now.
pub fn held_modifiers() -> impl Iterator<Item = u8> {
    CTRL_ALT_WIN.into_iter().chain(SHIFT).filter(|&key| unsafe { GetAsyncKeyState(key as i32) } < 0)
}

#[derive(Debug, PartialEq)]
enum Action {
    Start,
    Stop,
    Flip,
    /// Empty when the user pressed Esc.
    Captured(Vec<u8>),
}

#[derive(Default)]
struct Watcher {
    chord: Vec<u8>,
    toggle: bool,
    active: bool,
    /// Keys whose press was hidden, so their repeats and release have to be too.
    hidden: Vec<u8>,
    capture: Option<Vec<u8>>,
}

impl Watcher {
    /// Whether to hide the key from everyone else, and what it means.
    fn key(&mut self, key: u8, down: bool, is_down: impl Fn(u8) -> bool) -> (bool, Option<Action>) {
        let hidden = self.hidden.contains(&key);
        if !down {
            self.hidden.retain(|&k| k != key);
        }
        if let Some(captured) = &mut self.capture {
            if down {
                if !hidden {
                    self.hidden.push(key);
                }
                if !captured.contains(&key) && captured.len() < 4 {
                    captured.push(key);
                }
                return (true, None);
            }
            // The release of a key pressed before, like the Enter that started this.
            if !captured.contains(&key) {
                return (hidden, None);
            }
            let mut keys = self.capture.take().unwrap_or_default();
            // Ctrl + Shift + D, in whatever order they were pressed.
            keys.sort_by_key(|key| (!CTRL_ALT_WIN.contains(key), !SHIFT.contains(key)));
            if keys == [VK_ESCAPE as u8] {
                keys.clear();
            }
            return (true, Some(Action::Captured(keys)));
        }
        if down {
            let complete = self.chord.contains(&key)
                && self.chord.iter().all(|&other| other == key || is_down(other));
            if hidden || !complete {
                return (hidden, None);
            }
            self.hidden.push(key);
            self.active = true;
            return (true, Some(if self.toggle { Action::Flip } else { Action::Start }));
        }
        let ended = self.active && self.chord.contains(&key);
        if ended {
            self.active = false;
        }
        (hidden, (ended && !self.toggle).then_some(Action::Stop))
    }
}

/// Why these keys cannot be the shortcut: it is hidden from other apps, so it must not be
/// something people need for typing.
pub fn problem(keys: &[u8]) -> Option<&'static str> {
    let spare = |key: &u8| {
        matches!(*key as u16, VK_F1..=VK_F24 | VK_RCONTROL | VK_RMENU | VK_RSHIFT | VK_CAPITAL)
            || matches!(*key as u16, VK_PAUSE | VK_SCROLL | VK_INSERT | VK_APPS)
    };
    let fine = keys.iter().any(spare)
        || keys.len() > 1 && keys.iter().any(|key| CTRL_ALT_WIN.contains(key));
    (!fine).then_some("You need that key for typing. Add Ctrl, Alt or Win, or try F8.")
}

/// What is printed on the keys.
pub fn names(keys: &[u8]) -> Vec<String> {
    keys.iter().map(|&key| name(key, keys.len() == 1)).collect()
}

fn name(key: u8, alone: bool) -> String {
    let name = match key as u16 {
        VK_LCONTROL if alone => "Left Ctrl",
        VK_LCONTROL => "Ctrl",
        VK_RCONTROL => "Right Ctrl",
        VK_LMENU => "Alt",
        VK_RMENU => "Right Alt",
        VK_LSHIFT => "Shift",
        VK_RSHIFT => "Right Shift",
        VK_LWIN => "Win",
        VK_RWIN => "Right Win",
        VK_CAPITAL => "Caps Lock",
        VK_PAUSE => "Pause",
        VK_SCROLL => "Scroll Lock",
        VK_INSERT => "Insert",
        VK_APPS => "Menu",
        VK_SPACE => "Space",
        VK_F1..=VK_F24 => return format!("F{}", key as u16 - VK_F1 + 1),
        VK_0..=VK_9 | VK_A..=VK_Z => return (key as char).to_string(),
        _ => return windows_name(key),
    };
    name.into()
}

fn windows_name(key: u8) -> String {
    let mut name = [0u16; 32];
    unsafe {
        let code = MapVirtualKeyW(key as u32, MAPVK_VK_TO_VSC_EX);
        let extended = if code & 0xff00 != 0 { 1 << 24 } else { 0 };
        let code = ((code & 0xff) << 16 | extended) as i32;
        let len = GetKeyNameTextW(code, name.as_mut_ptr(), name.len() as i32);
        match len {
            0 => format!("Key {key}"),
            _ => String::from_utf16_lossy(&name[..len as usize]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: u8 = VK_LCONTROL as u8;
    const ALT: u8 = VK_LMENU as u8;
    const RIGHT_CTRL: u8 = VK_RCONTROL as u8;

    fn watcher(chord: &[u8], toggle: bool) -> Watcher {
        Watcher { chord: chord.to_vec(), toggle, ..Default::default() }
    }

    #[test]
    fn holding_one_key_starts_once_and_is_hidden() {
        let mut w = watcher(&[RIGHT_CTRL], false);
        let up = |_| false;
        assert_eq!(w.key(RIGHT_CTRL, true, up), (true, Some(Action::Start)));
        assert_eq!(w.key(RIGHT_CTRL, true, up), (true, None));
        assert_eq!(w.key(b'A', true, up), (false, None));
        assert_eq!(w.key(RIGHT_CTRL, false, up), (true, Some(Action::Stop)));
    }

    #[test]
    fn a_combination_needs_all_keys_and_leaves_normal_typing_alone() {
        let mut w = watcher(&[CTRL, ALT, b'D'], false);
        assert_eq!(w.key(b'D', true, |_| false), (false, None));
        assert_eq!(w.key(b'D', false, |_| false), (false, None));
        assert_eq!(w.key(b'D', true, |k| k == CTRL), (false, None));
        assert_eq!(w.key(b'D', false, |k| k == CTRL), (false, None));

        assert_eq!(w.key(b'D', true, |k| k == CTRL || k == ALT), (true, Some(Action::Start)));
        // Letting go of Ctrl ends it, and the D still held must not type.
        assert_eq!(w.key(CTRL, false, |k| k == ALT), (false, Some(Action::Stop)));
        assert_eq!(w.key(b'D', true, |k| k == ALT), (true, None));
        assert_eq!(w.key(b'D', false, |k| k == ALT), (true, None));
        assert_eq!(w.key(b'D', true, |_| false), (false, None));
    }

    #[test]
    fn toggle_flips_on_each_press_only() {
        let mut w = watcher(&[RIGHT_CTRL], true);
        for _ in 0..2 {
            assert_eq!(w.key(RIGHT_CTRL, true, |_| false), (true, Some(Action::Flip)));
            assert_eq!(w.key(RIGHT_CTRL, true, |_| false), (true, None));
            assert_eq!(w.key(RIGHT_CTRL, false, |_| false), (true, None));
        }
    }

    #[test]
    fn capture_collects_the_keys_and_hides_them() {
        let mut w = watcher(&[RIGHT_CTRL], false);
        w.capture = Some(Vec::new());
        // The Enter that pressed the button is released first.
        assert_eq!(w.key(VK_RETURN as u8, false, |_| false), (false, None));
        assert_eq!(w.key(b'D', true, |_| false), (true, None));
        assert_eq!(w.key(CTRL, true, |_| false), (true, None));
        let chord = Action::Captured(vec![CTRL, b'D']);
        assert_eq!(w.key(b'D', false, |_| false), (true, Some(chord)));
        assert_eq!(w.key(CTRL, false, |_| false), (true, None));
        assert!(w.capture.is_none() && w.hidden.is_empty());

        w.capture = Some(Vec::new());
        w.key(VK_ESCAPE as u8, true, |_| false);
        let cancelled = Some(Action::Captured(Vec::new()));
        assert_eq!(w.key(VK_ESCAPE as u8, false, |_| false), (true, cancelled));
    }

    #[test]
    fn keys_needed_for_typing_are_refused() {
        for bad in [&[][..], b"A", &[CTRL], &[VK_LSHIFT as u8, b'A'], b"AB"] {
            assert!(problem(bad).is_some(), "{bad:?}");
        }
        let f8 = VK_F8 as u8;
        for good in [&[RIGHT_CTRL][..], &[f8], &[CTRL, ALT, b'D'], &[VK_LSHIFT as u8, f8]] {
            assert!(problem(good).is_none(), "{good:?}");
        }
    }
}

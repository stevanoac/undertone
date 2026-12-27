//! Puts text at the cursor with Ctrl+V, then gives the user their own clipboard back.
//! Simulated typing is not an option: Notepad garbles it, even at 5 ms per character.

use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, KEYEVENTF_KEYUP, SendInput, VK_LCONTROL, VK_V,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
use windows_sys::w;

use crate::keys::{held_modifiers, key_input};
use crate::ui::{self, Overlay};

const CF_UNICODETEXT: u32 = 13;
// shortcut: a fixed wait for the app to read the clipboard, a slower app would paste the old
// content; use delayed rendering if that ever shows up
const PASTE_TIME: Duration = Duration::from_millis(300);

type Items = Vec<(u32, Vec<u8>)>;

/// The clipboard, open until dropped. It needs a window: opened without one, Windows lets
/// other apps in at the same time and refuses new content.
struct Clipboard(HWND);

impl Clipboard {
    fn open() -> Result<Self, &'static str> {
        let null = std::ptr::null_mut();
        let (class, title) = (w!("STATIC"), std::ptr::null());
        let window = unsafe {
            CreateWindowExW(0, class, title, 0, 0, 0, 0, 0, HWND_MESSAGE, null, null, null)
        };
        if window.is_null() {
            return Err("Windows did not open the clipboard");
        }
        // Another app may have it open for a moment.
        for _ in 0..20 {
            if unsafe { OpenClipboard(window) } != 0 {
                return Ok(Self(window));
            }
            sleep(Duration::from_millis(10));
        }
        unsafe { DestroyWindow(window) };
        Err("another app is using the clipboard")
    }

    fn read(&self, format: u32) -> Option<Vec<u8>> {
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return None;
            }
            let data = GlobalLock(handle) as *const u8;
            if data.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(data, GlobalSize(handle)).to_vec();
            GlobalUnlock(handle);
            Some(bytes)
        }
    }

    fn read_all(&self) -> Items {
        // These two point into the app that copied, so a copy of them is useless.
        let ole = unsafe {
            [
                RegisterClipboardFormatW(w!("DataObject")),
                RegisterClipboardFormatW(w!("Ole Private Data")),
            ]
        };
        let next = |&format: &u32| match unsafe { EnumClipboardFormats(format) } {
            0 => None,
            format => Some(format),
        };
        // List every format before reading any: a read in between ends the list early.
        let formats: Vec<u32> = std::iter::successors(next(&0), next).collect();
        formats
            .into_iter()
            // Graphics handles, not memory. Windows also offers images as CF_DIB, which is.
            .filter(|format| !matches!(format, 2 | 3 | 9 | 14 | 0x80..=0x8e | 0x200..=0x3ff))
            .filter(|format| !ole.contains(format))
            .filter_map(|format| Some((format, self.read(format)?)))
            .collect()
    }

    /// Replaces the content, and keeps it out of clipboard history and cloud sync.
    fn write(&self, items: &Items) -> Result<(), &'static str> {
        let private =
            unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        unsafe { EmptyClipboard() };
        if items.is_empty() {
            return Ok(());
        }
        let mut result = Ok(());
        for (format, bytes) in items.iter().chain([&(private, vec![0; 4])]) {
            unsafe {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                let data = GlobalLock(memory) as *mut u8;
                if data.is_null() {
                    result = Err("not enough memory for the clipboard");
                    continue;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
                GlobalUnlock(memory);
                // Windows owns the memory once this succeeds.
                if SetClipboardData(*format, memory).is_null() {
                    GlobalFree(memory);
                    result = Err("Windows refused the clipboard content");
                }
            }
        }
        result
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
            DestroyWindow(self.0);
        }
    }
}

/// Fails when the text did not get to the app.
pub fn paste_text(text: &str) -> Result<(), &'static str> {
    let ours: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_ne_bytes).collect();

    let clipboard = Clipboard::open()?;
    let saved = clipboard.read_all();
    let written = clipboard.write(&vec![(CF_UNICODETEXT, ours.clone())]);
    drop(clipboard);

    let pasted = written.and_then(|()| press_ctrl_v());
    if pasted.is_ok() {
        sleep(PASTE_TIME);
    }

    let restored = Clipboard::open().and_then(|clipboard| {
        let is_ours = |now: Vec<u8>| now.starts_with(&ours);
        // Leave it alone if the user copied something new in the meantime.
        if written.is_err() || clipboard.read(CF_UNICODETEXT).is_some_and(is_ours) {
            clipboard.write(&saved)?;
        }
        Ok(())
    });
    if let Err(err) = restored {
        ui::show(Overlay::Message(format!("What you had copied is gone: {err}.")));
    }
    pasted
}

fn press_ctrl_v() -> Result<(), &'static str> {
    // The user may still hold a shortcut like Ctrl + Alt + D, and Ctrl + Alt + V does not paste.
    let mut inputs: Vec<INPUT> =
        held_modifiers().map(|key| key_input(key as u16, KEYEVENTF_KEYUP)).collect();
    inputs.extend([
        key_input(VK_LCONTROL, 0),
        key_input(VK_V, 0),
        key_input(VK_V, KEYEVENTF_KEYUP),
        key_input(VK_LCONTROL, KEYEVENTF_KEYUP),
    ]);
    let sent =
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() { Ok(()) } else { Err("Windows blocked the paste") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses the real clipboard"]
    fn clipboard_comes_back_with_text_and_images() {
        let users = Clipboard::open().unwrap().read_all();

        // A 1x1 32-bit image: a 40-byte header and one pixel.
        let mut image = vec![0u8; 44];
        (image[0], image[4], image[8], image[12], image[14]) = (40, 1, 1, 1, 32);
        image[40..].copy_from_slice(&[1, 2, 3, 255]);
        let text: Vec<u8> = "mañana\0".encode_utf16().flat_map(u16::to_ne_bytes).collect();
        let round_trip = || {
            let ours = vec![(CF_UNICODETEXT, text.clone()), (8, image.clone())];
            Clipboard::open()?.write(&ours)?;
            let saved = Clipboard::open()?.read_all();
            Clipboard::open()?.write(&Items::new())?;
            Clipboard::open()?.write(&saved)?;
            let clipboard = Clipboard::open()?;
            Ok::<_, &str>((clipboard.read(CF_UNICODETEXT), clipboard.read(8)))
        };
        // Other apps look at every change, so give them the chance to get in the way.
        let results: Vec<_> = (0..50).map(|_| round_trip()).collect();

        // Before any assert, so a failure never costs the user their clipboard.
        Clipboard::open().unwrap().write(&users).unwrap();
        for result in results {
            let (got_text, got_image) = result.unwrap();
            assert!(got_text.unwrap().starts_with(&text));
            assert!(got_image.unwrap().starts_with(&image));
        }
    }
}

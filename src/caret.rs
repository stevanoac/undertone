//! Finds the blinking text cursor of the app the user is typing in.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::LazyLock;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::core::{BOOL, Interface};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId,
    OBJID_CARET,
};

use crate::keys;
use crate::ui::{self, Overlay};

const EACH: Duration = Duration::from_millis(200);

/// Reports the cursor to the overlay once, and then for as long as the user talks. On a thread of
/// its own, because an app that hangs also keeps us waiting for its answer.
pub fn follow() {
    static ASK: LazyLock<Sender<()>> = LazyLock::new(|| {
        let (ask, asked) = channel();
        std::thread::spawn(move || {
            let finder = Finder::new();
            while asked.recv().is_ok() {
                loop {
                    // Answers everyone who asked until now.
                    while asked.try_recv().is_ok() {}
                    ui::show(Overlay::Caret(finder.find()));
                    std::thread::sleep(EACH);
                    if !keys::talking() {
                        break;
                    }
                }
            }
        });
        ask
    });
    let _ = ASK.send(());
}

pub struct Finder {
    automation: Option<IUIAutomation>,
}

impl Finder {
    /// Only for the thread it is made on.
    pub fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            Self { automation: CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() }
        }
    }

    /// Where it is on the screen. None when the app does not say.
    pub fn find(&self) -> Option<RECT> {
        unsafe {
            let window = GetForegroundWindow();
            let mut info =
                GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            GetGUIThreadInfo(GetWindowThreadProcessId(window, null_mut()), &mut info);
            let focus = if info.hwndFocus.is_null() { window } else { info.hwndFocus };
            let mut area = RECT::default();
            GetWindowRect(window, &mut area);
            // Some apps keep a tiny or forgotten one.
            let real = |caret: &RECT| {
                (4..400).contains(&(caret.bottom - caret.top))
                    && (area.left..=area.right).contains(&caret.left)
                    && (area.top..=area.bottom).contains(&caret.bottom)
            };
            // The last way makes browsers do extra work, so only when the others fail.
            from_windows(&info)
                .filter(real)
                .or_else(|| from_accessibility(focus).filter(real))
                .or_else(|| self.automated().filter(real))
        }
    }

    /// Newer Windows apps.
    unsafe fn automated(&self) -> Option<RECT> {
        unsafe {
            let element = self.automation.as_ref()?.GetFocusedElement().ok()?;
            let caret = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
                .and_then(|text| text.GetCaretRange(&mut BOOL::default()));
            let range = caret.or_else(|_| {
                element
                    .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)?
                    .GetSelection()?
                    .GetElement(0)
            });
            let range = range.ok()?;
            if let Some(found) = last_line(&range) {
                return Some(RECT { left: found.right, ..found });
            }
            // An empty range often has no place, but the letters around it do.
            let next = range.Clone().ok()?;
            next.ExpandToEnclosingUnit(TextUnit_Character).ok()?;
            if let Some(found) = last_line(&next) {
                return Some(RECT { right: found.left, ..found });
            }
            range.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1).ok()?;
            last_line(&range).map(|found| RECT { left: found.right, ..found })
        }
    }
}

/// Classic Windows apps.
unsafe fn from_windows(info: &GUITHREADINFO) -> Option<RECT> {
    if info.hwndCaret.is_null() {
        return None;
    }
    let caret = info.rcCaret;
    let mut at = POINT { x: caret.left, y: caret.top };
    unsafe { ClientToScreen(info.hwndCaret, &mut at) };
    let (width, height) = (caret.right - caret.left, caret.bottom - caret.top);
    Some(RECT { left: at.x, top: at.y, right: at.x + width, bottom: at.y + height })
}

/// Browsers, and apps made with one, like Discord.
unsafe fn from_accessibility(focus: *mut c_void) -> Option<RECT> {
    unsafe {
        let mut found = null_mut();
        AccessibleObjectFromWindow(HWND(focus), OBJID_CARET as u32, &IAccessible::IID, &mut found)
            .ok()?;
        if found.is_null() {
            return None;
        }
        let caret = IAccessible::from_raw(found);
        let (mut left, mut top, mut width, mut height) = (0, 0, 0, 0);
        caret.accLocation(&mut left, &mut top, &mut width, &mut height, &VARIANT::from(0)).ok()?;
        Some(RECT { left, top, right: left + width, bottom: top + height })
    }
}

/// The last of the rectangles that a piece of text covers.
unsafe fn last_line(range: &IUIAutomationTextRange) -> Option<RECT> {
    unsafe {
        let array = range.GetBoundingRectangles().ok()?;
        if array.is_null() {
            return None;
        }
        // Left, top, width and height of each.
        let count = SafeArrayGetUBound(array, 1).map_or(0, |last| last + 1);
        let mut data = null_mut();
        let mut found = None;
        if count >= 4 && SafeArrayAccessData(array, &mut data).is_ok() {
            let numbers = std::slice::from_raw_parts(data as *const f64, count as usize);
            if let [left, top, width, height] = numbers[count as usize / 4 * 4 - 4..][..4] {
                found = Some(RECT {
                    left: left as i32,
                    top: top as i32,
                    right: (left + width) as i32,
                    bottom: (top + height) as i32,
                });
            }
            let _ = SafeArrayUnaccessData(array);
        }
        let _ = SafeArrayDestroy(array);
        found.filter(|line| line.bottom > line.top)
    }
}

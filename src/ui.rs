//! The tray icon with its menu, and the small overlay shown while dictating. One window does both.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::PCWSTR;
use windows_sys::w;

use crate::draw::{Canvas, Color, Text};
use crate::settings::Spot;
use crate::speech::Job;
use crate::{Result, caret, keys, model, settings, window};

const WM_OVERLAY: u32 = WM_APP;
const WM_TRAY: u32 = WM_APP + 1;
const MESSAGE_TIMER: usize = 1;
const FRAME_TIMER: usize = 2;
/// How long to wait for an app to say where its cursor is.
const CARET_TIME: Duration = Duration::from_millis(250);

const MENU_SETTINGS: usize = 1;
const MENU_QUIT: usize = 2;

// Sizes at 100% scaling.
const HEIGHT: f32 = 34.0;
const PADDING: f32 = 14.0;
const GAP: f32 = 10.0;
/// Length of the line that points at the cursor.
const MARK: f32 = 8.0;
const BARS: usize = 12;
const BAR: f32 = 3.0;
const BAR_STEP: f32 = 6.0;
const WAVE: f32 = BARS as f32 * BAR_STEP - (BAR_STEP - BAR);

// The dark colours of settings.html.
const BACKGROUND: Color = [32.0, 31.0, 30.0];
const EDGE: Color = [78.0, 76.0, 73.0];
const BRIGHT: Color = [243.0, 242.0, 240.0];
const DIM: Color = [172.0, 168.0, 163.0];
const ACCENT: Color = [255.0, 138.0, 101.0];

pub enum Overlay {
    Listening,
    /// Loudness of the microphone, 0 to 1.
    Level(f32),
    /// Where the text cursor is, None when the app does not say.
    Caret(Option<RECT>),
    /// The key is up, the last words are on their way.
    Working,
    Message(String),
    Done,
}

#[derive(PartialEq)]
enum View {
    Hidden,
    Listening,
    Working,
    Message(String),
}

enum Anchor {
    Waiting(Instant),
    Caret(RECT),
    /// Top or bottom of the screen.
    Screen,
}

struct State {
    view: View,
    /// What it says: the state or a message, and the model. Stays while it closes.
    words: (String, String),
    /// The same as pictures, for a scale.
    texts: Option<(f32, Text, Text)>,
    /// Width of the state or message, and how much of the sound waves is unfolded, 0 to 1.
    room: f32,
    wave: f32,
    pill: bool,
    /// The newest loudness is last.
    levels: [f32; BARS],
    /// Height of each bar, which follows the loudness smoothly.
    bars: [f32; BARS],
    /// 0 is closed, 1 is open.
    open: f32,
    anchor: Anchor,
    at: Option<(f32, f32)>,
    monitor: HMONITOR,
    /// Animations are off in Windows.
    still: bool,
    drawn: Instant,
    jobs: Sender<Job>,
    /// Sent by Explorer when it restarts and has forgotten all tray icons.
    taskbar_created: u32,
}

impl State {
    fn new(jobs: Sender<Job>) -> Self {
        Self {
            view: View::Hidden,
            words: Default::default(),
            texts: None,
            room: 0.0,
            wave: 0.0,
            pill: false,
            levels: [0.0; BARS],
            bars: [0.0; BARS],
            open: 0.0,
            anchor: Anchor::Screen,
            at: None,
            monitor: null_mut(),
            still: false,
            drawn: Instant::now(),
            jobs,
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}
static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Changes the overlay, from any thread.
pub fn show(overlay: Overlay) {
    let window = WINDOW.load(Ordering::Relaxed);
    if window.is_null() {
        return;
    }
    let overlay = Box::into_raw(Box::new(overlay));
    unsafe {
        if PostMessageW(window, WM_OVERLAY, 0, overlay as LPARAM) == 0 {
            drop(Box::from_raw(overlay));
        }
    }
}

pub fn fatal(message: &str) {
    let message: Vec<u16> = message.encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(null_mut(), message.as_ptr(), w!("Undertone"), MB_ICONERROR) };
}

/// Two running copies would both type.
pub fn only_instance() -> Result<()> {
    // Never closed: Windows frees the name when the app exits.
    let mutex = unsafe { CreateMutexW(null(), 0, w!("Local\\undertone")) };
    if !mutex.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Err("Already running. Look for the microphone in the hidden icons.".into());
    }
    Ok(())
}

/// Creates the window and the tray icon. They work while this thread runs [`run`].
pub fn create(jobs: Sender<Job>) -> Result<()> {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: w!("undertone"),
            ..Default::default()
        };
        RegisterClassW(&class);
        STATE.set(Some(State::new(jobs)));
        // Never takes focus or clicks: the text has to go to the app underneath.
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class.lpszClassName,
            w!("Undertone"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        if window.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION);
        WINDOW.store(window, Ordering::Relaxed);
        tray(window, NIM_ADD);
    }
    Ok(())
}

pub fn run() {
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Tells everything here and the speech thread about new settings.
pub fn settings_changed() {
    tray(WINDOW.load(Ordering::Relaxed), NIM_MODIFY);
    with_state(|s| {
        let _ = s.jobs.send(Job::Settings);
    });
}

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(|state| f(state.as_mut().expect("the window exists")))
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            WM_OVERLAY => change(window, *Box::from_raw(lparam as *mut Overlay)),
            WM_TIMER if wparam == FRAME_TIMER => frame(window),
            WM_TIMER => {
                KillTimer(window, MESSAGE_TIMER);
                let held = keys::talking();
                with_state(|s| s.turn(if held { View::Listening } else { View::Hidden }));
                animate(window);
            }
            WM_TRAY if matches!(lparam as u32, WM_LBUTTONUP | WM_RBUTTONUP) => menu(window),
            // Locking the PC hides the key release from us, and it must not keep recording.
            WM_WTSSESSION_CHANGE => keys::set_talking(false),
            // The taskbar may have changed between light and dark.
            WM_SETTINGCHANGE => tray(window, NIM_MODIFY),
            WM_DESTROY => {
                tray(window, NIM_DELETE);
                PostQuitMessage(0);
            }
            _ if message >= 0xC000 && message == with_state(|s| s.taskbar_created) => {
                tray(window, NIM_ADD)
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
    }
    0
}

fn change(window: HWND, overlay: Overlay) {
    match overlay {
        Overlay::Level(level) => window::level(bar(level)),
        Overlay::Listening => window::talking(true),
        Overlay::Caret(_) => {}
        _ => window::talking(false),
    }
    let changed = with_state(|state| {
        let message = matches!(state.view, View::Message(_));
        let view = match overlay {
            Overlay::Level(level) => {
                state.levels.rotate_left(1);
                state.levels[BARS - 1] = bar(level);
                return false;
            }
            Overlay::Caret(found) => {
                state.anchor = match (&state.anchor, found) {
                    (Anchor::Waiting(_) | Anchor::Caret(_), Some(caret)) => Anchor::Caret(caret),
                    (Anchor::Waiting(_), None) => Anchor::Screen,
                    _ => return false,
                };
                // Shown until the next frame at the latest.
                return state.view != View::Hidden;
            }
            Overlay::Message(text) => View::Message(text),
            Overlay::Listening => View::Listening,
            // A message stays until its time is up.
            _ if message => return false,
            Overlay::Working => View::Working,
            // The key may be down again already.
            Overlay::Done if state.view == View::Working => View::Hidden,
            Overlay::Done => return false,
        };
        let starts = view == View::Listening;
        if starts || state.view == View::Hidden {
            state.start(starts);
        }
        state.turn(view);
        true
    });
    if changed {
        let length = with_state(|s| match &s.view {
            View::Message(text) => text.chars().count() as u32,
            _ => 0,
        });
        unsafe {
            if length > 0 {
                // Long enough to read.
                SetTimer(window, MESSAGE_TIMER, 1500 + 60 * length, None);
            } else {
                KillTimer(window, MESSAGE_TIMER);
            }
        }
        animate(window);
    }
}

/// Draws until everything has come to rest.
fn animate(window: HWND) {
    with_state(|s| s.drawn = Instant::now());
    unsafe { SetTimer(window, FRAME_TIMER, USER_TIMER_MINIMUM, None) };
    frame(window);
}

fn frame(window: HWND) {
    if !with_state(|state| state.frame(window)) {
        unsafe { KillTimer(window, FRAME_TIMER) };
    }
}

impl State {
    /// Appears anew. `follows` when the user starts to talk, so there may be a cursor.
    fn start(&mut self, follows: bool) {
        self.anchor = if follows && settings::get().overlay == Spot::Cursor {
            caret::follow();
            Anchor::Waiting(Instant::now())
        } else {
            Anchor::Screen
        };
        self.levels = [0.0; BARS];
        self.at = None;
        self.open = 0.0;
        let mut animations = 1i32;
        unsafe {
            let to = (&raw mut animations).cast();
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, to, 0);
            self.monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        }
        self.still = animations == 0;
    }

    fn turn(&mut self, view: View) {
        if view != View::Hidden {
            let settings = settings::get();
            self.pill = settings.pill;
            let model = settings.model.filter(|_| settings.overlay_model);
            let model = model.map_or(String::new(), |folder| model::label(&folder));
            self.words = match &view {
                View::Message(text) => (text.clone(), String::new()),
                View::Working => ("Writing".into(), model),
                _ => ("Listening".into(), model),
            };
            self.texts = None;
        }
        self.view = view;
    }

    /// Draws the next moment. False when nothing will move any more.
    fn frame(&mut self, window: HWND) -> bool {
        let passed = self.drawn.elapsed().as_secs_f32().min(0.05);
        self.drawn = Instant::now();
        if let Anchor::Waiting(since) = self.anchor {
            if since.elapsed() < CARET_TIME && self.view != View::Hidden {
                return true;
            }
            self.anchor = Anchor::Screen;
        }
        let shown = self.view != View::Hidden;
        self.open = match (self.still, shown) {
            (true, _) => shown as i32 as f32,
            (_, true) => (self.open + passed / 0.22).min(1.0),
            (_, false) => (self.open - passed / 0.14).max(0.0),
        };
        if self.open == 0.0 && !shown {
            unsafe { ShowWindow(window, SW_HIDE) };
            return false;
        }
        for (i, bar) in self.bars.iter_mut().enumerate() {
            *bar += (self.levels[i] - *bar) * (1.0 - (-18.0 * passed).exp());
        }

        let caret = if let Anchor::Caret(caret) = self.anchor { Some(caret) } else { None };
        let (area, scale) = unsafe {
            let monitor = match &caret {
                Some(caret) => MonitorFromRect(caret, MONITOR_DEFAULTTONEAREST),
                None => self.monitor,
            };
            let mut info =
                MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(monitor, &mut info);
            let (mut dpi, mut unused) = (96, 0);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut unused);
            (info.rcWork, dpi as f32 / 96.0)
        };
        let width = self.measure(scale, passed);
        let (left, top, mark) = match caret {
            Some(caret) => beside(caret, area, width, scale),
            None => {
                let top = if settings::get().overlay == Spot::Top {
                    area.top as f32 + 24.0 * scale
                } else {
                    area.bottom as f32 - (24.0 + HEIGHT) * scale
                };
                ((area.left + area.right) as f32 / 2.0 - width / 2.0, top, None)
            }
        };
        // Glides along when the cursor moves.
        let (x, y) = self.at.unwrap_or((left, top));
        let part = if self.still || caret.is_none() { 1.0 } else { 1.0 - (-16.0 * passed).exp() };
        let near = (left - x).abs() + (top - y).abs() < 1.0;
        let at = if near { (left, top) } else { (x + (left - x) * part, y + (top - y) * part) };
        self.at = Some(at);

        let canvas = self.draw(width, scale, mark);
        canvas.show(window, at.0.round() as i32, at.1.round() as i32, (self.open * 1.6).min(1.0));
        unsafe {
            if IsWindowVisible(window) == 0 {
                let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE;
                SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, flags);
            }
        }
        let folding = self.view == View::Working && self.wave > 0.0;
        self.view == View::Listening || folding || self.open < 1.0 || !near
    }

    /// Prepares the texts and gives the width of the whole bar, `passed` seconds later.
    fn measure(&mut self, scale: f32, passed: f32) -> f32 {
        if self.texts.as_ref().is_none_or(|(for_scale, ..)| *for_scale != scale) {
            let text = |text: &str, bold| Text::new(text, 13.0 * scale, bold);
            self.texts = Some((scale, text(&self.words.0, true), text(&self.words.1, false)));
        }
        let (_, first, second) = self.texts.as_ref().expect("made above");
        let wave = (self.view == View::Listening) as i32 as f32;
        let room = first.width as f32;
        if self.view != View::Hidden {
            if self.still || self.open < 0.2 || matches!(self.view, View::Message(_)) {
                (self.wave, self.room) = (wave, room);
            } else {
                let part = 1.0 - (-14.0 * passed).exp();
                self.wave += (wave - self.wave) * part;
                self.room += (room - self.room) * part;
                if (wave - self.wave).abs() < 0.005 {
                    (self.wave, self.room) = (wave, room);
                }
            }
        }
        let name = if self.words.1.is_empty() { 0.0 } else { second.width as f32 + GAP * scale };
        (2.0 * PADDING + (WAVE + GAP) * self.wave) * scale + self.room + name
    }

    /// `mark` is where the line to the cursor goes, and whether the bar is above the cursor.
    fn draw(&self, width: f32, scale: f32, mark: Option<(f32, bool)>) -> Canvas {
        let line = if mark.is_some() { MARK * scale } else { 0.0 };
        let mut canvas = Canvas::new(width.ceil() as i32, (HEIGHT * scale + line).ceil() as i32);
        let height = HEIGHT * scale;
        let above = mark.is_some_and(|(_, above)| above);
        let top = if above { 0.0 } else { line };
        // Grows out of the line, or out of its own middle.
        let grown = 1.0 - (1.0 - self.open).powi(3);
        let (from, edge) = match mark {
            Some((x, above)) => (x, if above { height } else { line }),
            None => (width / 2.0, height / 2.0),
        };
        let (wide, high) = (0.4 + 0.6 * grown, 0.6 + 0.4 * grown);
        let shape = [from * (1.0 - wide), edge + (top - edge) * high, width * wide, height * high];
        let radius = if self.pill { height / 2.0 } else { 8.0 * scale };
        let thin = scale.round().max(1.0);
        let inside =
            [shape[0] + thin, shape[1] + thin, shape[2] - 2.0 * thin, shape[3] - 2.0 * thin];
        canvas.round(shape, radius, EDGE, 1.0);
        canvas.round(inside, radius - thin, BACKGROUND, 1.0);
        if let Some((x, _)) = mark {
            let thick = (2.0 * scale).round();
            let y = if above { height } else { line * (1.0 - grown) };
            canvas.round([(x - thick / 2.0).round(), y, thick, line * grown], 0.0, ACCENT, 1.0);
        }

        let alpha = ((grown - 0.8) / 0.2).clamp(0.0, 1.0);
        let (middle, mut x) = (top + height / 2.0, PADDING * scale);
        let Some((_, first, second)) = &self.texts else { return canvas };
        if self.wave > 0.0 {
            // Folds to the left when the talking is over.
            for (i, bar) in self.bars.iter().enumerate() {
                let tall = (3.0 + 15.0 * bar) * scale * self.wave;
                let left = x + i as f32 * BAR_STEP * scale * self.wave;
                let bar = [left, middle - tall / 2.0, BAR * scale, tall];
                canvas.round(bar, BAR * scale / 2.0, ACCENT, alpha * self.wave);
            }
            x += (WAVE + GAP) * scale * self.wave;
        }
        canvas.text(first, x, middle, BRIGHT, alpha);
        x += self.room + GAP * scale;
        canvas.text(second, x, middle, DIM, alpha);
        canvas
    }
}

/// Under the cursor, or above it when there is no room: left, top and the mark for [`State::draw`].
fn beside(caret: RECT, area: RECT, width: f32, scale: f32) -> (f32, f32, Option<(f32, bool)>) {
    let space = 8.0 * scale;
    let (first, last) = (area.left as f32 + space, area.right as f32 - width - space);
    let left = (caret.left as f32 - 20.0 * scale).min(last).max(first);
    // Not on the round ends.
    let end = HEIGHT / 2.0 * scale;
    let mark = (caret.left as f32 - left).clamp(end, width - end);
    let (height, gap) = ((HEIGHT + MARK) * scale, 2.0 * scale);
    let under = caret.bottom as f32 + gap;
    if under + height <= area.bottom as f32 {
        (left, under, Some((mark, false)))
    } else {
        (left, caret.top as f32 - gap - height, Some((mark, true)))
    }
}
/// Bar height for a loudness, both 0 to 1. Hearing is logarithmic: -55 dB is empty, -15 dB full.
fn bar(level: f32) -> f32 {
    ((20.0 * level.max(1e-6).log10() + 55.0) / 40.0).clamp(0.0, 1.0)
}

fn menu(window: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("Settings"));
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));

        let mut at = POINT::default();
        GetCursorPos(&mut at);
        // Without this the menu stays open when the user clicks elsewhere.
        SetForegroundWindow(window);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            0,
            window,
            null(),
        ) as usize;
        DestroyMenu(menu);
        match picked {
            MENU_SETTINGS => window::open(),
            MENU_QUIT => {
                DestroyWindow(window);
            }
            _ => {}
        }
    }
}

fn tray(window: HWND, action: u32) {
    let icon = if action == NIM_DELETE {
        null_mut()
    } else {
        tray_icon()
    };
    let settings = settings::get();
    let tip = format!(
        "Undertone: {} {}",
        if settings.toggle { "tap" } else { "hold" },
        keys::names(&settings.shortcut).join(" + "),
    );
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    // The last place stays 0, which ends the text.
    for (to, from) in data.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
        *to = from;
    }
    unsafe {
        Shell_NotifyIconW(action, &data);
        if !icon.is_null() {
            DestroyIcon(icon);
        }
    }
}

/// Whether Windows is in light mode: SystemUsesLightTheme for the taskbar, AppsUseLightTheme
/// for windows.
pub fn is_light(what: &str) -> bool {
    let what: Vec<u16> = what.encode_utf16().chain([0]).collect();
    let mut light = 0u32;
    let mut size = size_of::<u32>() as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            what.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut light).cast(),
            &mut size,
        )
    };
    light == 1
}

/// The microphone without a background, black for a light taskbar and white for a dark one.
fn tray_icon() -> HICON {
    // Numbers from assets/undertone.rc.
    let id = if is_light("SystemUsesLightTheme") { 2 } else { 3 };
    unsafe {
        let (width, height) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let app = GetModuleHandleW(null());
        LoadImageW(app, id as PCWSTR, IMAGE_ICON, width, height, LR_DEFAULTCOLOR)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Where the overlay is, while it shows.
    pub fn place() -> Option<RECT> {
        let window = WINDOW.load(Ordering::Relaxed);
        let mut rect = RECT::default();
        unsafe { (IsWindowVisible(window) != 0 && GetWindowRect(window, &mut rect) != 0).then_some(rect) }
    }

    fn state() -> State {
        State::new(std::sync::mpsc::channel().0)
    }

    #[test]
    fn it_stays_on_the_screen_and_off_the_text() {
        let area = RECT { left: 0, top: 0, right: 1000, bottom: 800 };
        let caret = |x, y| RECT { left: x, top: y, right: x + 1, bottom: y + 20 };
        assert_eq!(beside(caret(300, 100), area, 200.0, 1.0), (280.0, 122.0, Some((20.0, false))));
        let (left, top, mark) = beside(caret(995, 780), area, 200.0, 1.0);
        assert_eq!((left, mark), (792.0, Some((183.0, true))));
        assert!(top + HEIGHT + MARK < 780.0);
        assert_eq!(beside(caret(0, 100), area, 200.0, 1.0).0, 8.0);
    }

    /// Saves pictures of every look to the folder in LOOKS.
    #[test]
    #[ignore = "makes pictures to look at"]
    fn picture_every_look() {
        let folder = std::path::PathBuf::from(std::env::var_os("LOOKS").unwrap());
        for scale in [1.0, 1.5] {
            let mut all = Vec::new();
            for (view, pill, mark, open) in [
                (View::Listening, false, Some((20.0, false)), 0.1),
                (View::Listening, false, Some((20.0, false)), 0.35),
                (View::Listening, false, Some((20.0, false)), 1.0),
                (View::Listening, true, Some((20.0, false)), 1.0),
                (View::Working, false, Some((20.0, true)), 1.0),
                (View::Working, true, None, 1.0),
                (View::Message("Heard another language, please repeat".into()), false, None, 1.0),
                (View::Message("Heard another language, please repeat".into()), true, Some((20.0, false)), 1.0),
            ] {
                let mut state = state();
                state.turn(view);
                let named = !matches!(state.view, View::Message(_)) && open < 1.0 || pill;
                state.words.1 = if named { "Parakeet v2".into() } else { String::new() };
                // Finds its size while it is closed.
                state.measure(scale, 0.0);
                state.pill = pill;
                state.open = open;
                for (i, bar) in state.bars.iter_mut().enumerate() {
                    *bar = (i as f32 * 1.7).sin().abs();
                }
                let mut width = state.measure(scale, 0.0);
                // Halfway through folding the waves.
                if state.view == View::Working && pill {
                    state.wave = 0.5;
                    width = state.measure(scale, 0.0);
                }
                all.push(state.draw(width, scale, mark.map(|(x, above)| (x * scale, above))));
            }
            crate::draw::tests::save_all(&folder.join(format!("looks-{scale}.bmp")), &all);
        }
    }
}
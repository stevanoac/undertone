//! The window with settings, words and history. Its page is settings.html, drawn by the WebView2 that comes with
//! Windows. Everything it uses is freed when it closes.

use std::cell::RefCell;
use std::num::NonZeroIsize;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};

use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::PCWSTR;
use windows_sys::w;
use wry::raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

use crate::ui::Overlay;
use crate::words::Word;
use crate::{Result, change_settings, history, keys, mic, model, settings, ui};

const WM_CAPTURED: u32 = WM_APP;
const WM_MICROPHONES: u32 = WM_APP + 1;
const WM_HISTORY: u32 = WM_APP + 2;
const WM_PICK_MODEL: u32 = WM_APP + 3;
const WM_TRIED: u32 = WM_APP + 4;

// Size at 100% scaling. The page is laid out for it.
const WIDTH: i32 = 460;
const HEIGHT: i32 = 732;
// The caption is never drawn, see WM_NCCALCSIZE, but it gives the shadow and round corners.
const STYLE: WINDOW_STYLE = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;

// The page's own background, --color-paper.
const LIGHT: (u8, u8, u8) = (246, 245, 243);
const DARK: (u8, u8, u8) = (32, 31, 30);

static WINDOW: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(null_mut());

struct Page {
    view: WebView,
    // The page's profile, which has to outlive it.
    _context: WebContext,
    microphones: Vec<(String, String)>,
    /// What happens with the chosen model, or went wrong with it.
    about_model: &'static str,
}

/// A model folder and whether it works.
type Tried = (String, std::result::Result<(), &'static str>);

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

struct Parent(HWND);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        let handle = NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?;
        let handle = RawWindowHandle::Win32(Win32WindowHandle::new(handle));
        // The window lives as long as the page in it, see WM_DESTROY.
        Ok(unsafe { WindowHandle::borrow_raw(handle) })
    }
}

/// Opens the window, or brings it back to the front.
pub fn open() {
    let window = WINDOW.load(Ordering::Relaxed);
    if !window.is_null() {
        unsafe {
            ShowWindow(window, SW_RESTORE);
            SetForegroundWindow(window);
        }
    } else if let Err(err) = create() {
        let window = WINDOW.load(Ordering::Relaxed);
        if !window.is_null() {
            unsafe { DestroyWindow(window) };
        }
        ui::fatal(&format!(
            "The Undertone window did not open. It needs Microsoft Edge WebView2, which normally \
             comes with Windows.\n\nDetails: {err}"
        ));
    }
}

fn create() -> Result<()> {
    let window = unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: GetModuleHandleW(null()),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            // Number from assets/undertone.rc.
            hIcon: LoadIconW(GetModuleHandleW(null()), 1 as PCWSTR),
            lpszClassName: w!("undertone-settings"),
            ..Default::default()
        };
        // Fails harmlessly the second time.
        RegisterClassW(&class);

        let mut mouse = POINT::default();
        GetCursorPos(&mut mouse);
        let monitor = MonitorFromPoint(mouse, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut unused) = (96, 0);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut unused);
        let scale = |size: i32| size * dpi as i32 / 96;
        let area = info.rcWork;
        let (width, height) = (scale(WIDTH), scale(HEIGHT).min(area.bottom - area.top));

        // Shown by the page once it is ready, so it never flashes empty.
        CreateWindowExW(
            0,
            class.lpszClassName,
            w!("Undertone"),
            STYLE,
            (area.left + area.right - width) / 2,
            (area.top + area.bottom - height) / 2,
            width,
            height,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        )
    };
    if window.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    WINDOW.store(window, Ordering::Relaxed);
    unsafe {
        let margins = MARGINS { cyTopHeight: 1, ..Default::default() };
        DwmExtendFrameIntoClientArea(window, &margins);
        // Has the caption removed before the page takes its size.
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        SetWindowPos(window, null_mut(), 0, 0, 0, 0, flags);
    }
    dress(window);

    let mut context = WebContext::new(Some(settings::folder("LOCALAPPDATA").join("webview")));
    let (r, g, b) = if ui::is_light("AppsUseLightTheme") { LIGHT } else { DARK };
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_html(include_str!("settings.html"))
        .with_background_color((r, g, b, 255))
        .with_ipc_handler(|request| {
            if let Ok(message) = serde_json::from_str(request.body()) {
                receive(&message);
            }
        })
        .with_devtools(false)
        .with_hotkeys_zoom(false)
        .with_browser_accelerator_keys(false)
        .with_default_context_menus(false)
        .build(&Parent(window))?;
    if WINDOW.load(Ordering::Relaxed).is_null() {
        // Closed again while the page was loading.
        return Ok(());
    }
    PAGE.set(Some(Page { view, _context: context, microphones: Vec::new(), about_model: "" }));
    refresh();

    // Asking the audio system can take a moment, and the keyboard hook must not wait for it.
    let to = window as isize;
    std::thread::spawn(move || {
        let list = Box::into_raw(Box::new(mic::microphones()));
        unsafe {
            if PostMessageW(to as HWND, WM_MICROPHONES, 0, list as LPARAM) == 0 {
                drop(Box::from_raw(list));
            }
        }
    });
    Ok(())
}

/// Border and shadow for light or dark mode.
fn dress(window: HWND) {
    let dark = !ui::is_light("AppsUseLightTheme") as i32;
    let attribute = DWMWA_USE_IMMERSIVE_DARK_MODE as u32;
    unsafe { DwmSetWindowAttribute(window, attribute, (&raw const dark).cast(), 4) };
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            WM_CAPTURED => {
                take_shortcut(wparam.to_ne_bytes().into_iter().filter(|&key| key != 0).collect())
            }
            WM_MICROPHONES => {
                let list = *Box::from_raw(lparam as *mut Vec<(String, String)>);
                PAGE.with_borrow_mut(|page| {
                    if let Some(page) = page {
                        page.microphones = list;
                    }
                });
                refresh();
            }
            WM_HISTORY => show_history(),
            WM_PICK_MODEL => match pick_folder(window) {
                Ok(Some(folder)) => add_models(Path::new(&folder)),
                Ok(None) => {}
                Err(_) => about_model("Windows did not open the folder list"),
            },
            WM_TRIED => {
                let (folder, result) = *Box::from_raw(lparam as *mut Tried);
                about_model(result.err().unwrap_or_default());
                if result.is_ok() {
                    change_settings(|s| {
                        s.model = Some(folder.clone());
                        s.add_models(vec![folder]);
                    });
                }
            }
            // The page covers the whole window, with its own title bar.
            WM_NCCALCSIZE if wparam != 0 => {}
            // Keys must not stay captured when the user has moved on.
            WM_ACTIVATE if wparam & 0xffff == WA_INACTIVE as usize => {
                if keys::stop_capture() {
                    refresh();
                }
            }
            WM_SETTINGCHANGE => dress(window),
            WM_DPICHANGED => {
                let to = &*(lparam as *const RECT);
                let (width, height) = (to.right - to.left, to.bottom - to.top);
                SetWindowPos(window, null_mut(), to.left, to.top, width, height, SWP_NOZORDER);
            }
            WM_DESTROY => {
                keys::stop_capture();
                WINDOW.store(null_mut(), Ordering::Relaxed);
                drop(PAGE.take());
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
    }
    0
}

/// Takes the keys the user pressed, none for Esc. Called from the keyboard hook, which has to
/// return quickly.
pub fn captured(keys: &[u8]) {
    let mut packed = [0u8; size_of::<usize>()];
    packed[..keys.len()].copy_from_slice(keys);
    let window = WINDOW.load(Ordering::Relaxed);
    if !window.is_null() {
        unsafe { PostMessageW(window, WM_CAPTURED, usize::from_ne_bytes(packed), 0) };
    }
}

fn take_shortcut(keys: Vec<u8>) {
    let problem = if keys.is_empty() { None } else { keys::problem(&keys) };
    if keys.is_empty() || problem.is_some() {
        refresh();
    } else {
        change_settings(|s| s.shortcut = keys);
    }
    if let Some(problem) = problem {
        call("problem", json!(problem));
    }
}

/// Windows' own dialog. None when the user cancels.
fn pick_folder(owner: HWND) -> windows::core::Result<Option<String>> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::*;
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(windows::core::w!("Choose a folder with a speech model"))?;
        if dialog.Show(Some(windows::Win32::Foundation::HWND(owner))).is_err() {
            return Ok(None);
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let folder = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(folder.ok())
    }
}

fn add_models(folder: &Path) {
    let found: Vec<String> =
        model::find(folder).iter().map(|path| path.to_string_lossy().into_owned()).collect();
    match &found[..] {
        [] => about_model("No model found in that folder"),
        [one] => try_model(one.clone()),
        _ => {
            change_settings(|s| s.add_models(found));
            about_model("Found several, choose one");
        }
    }
}

/// Switches to the model if it works. Loading it takes seconds, so not on this thread.
fn try_model(folder: String) {
    about_model(TRYING);
    let to = WINDOW.load(Ordering::Relaxed) as isize;
    std::thread::spawn(move || {
        let result = model::try_out(Path::new(&folder));
        let tried: *mut Tried = Box::into_raw(Box::new((folder, result)));
        unsafe {
            if PostMessageW(to as HWND, WM_TRIED, 0, tried as LPARAM) == 0 {
                drop(Box::from_raw(tried));
            }
        }
    });
}

const TRYING: &str = "Trying it out…";

fn about_model(text: &'static str) {
    PAGE.with_borrow_mut(|page| {
        if let Some(page) = page {
            page.about_model = text;
        }
    });
    refresh();
}

/// Says that something was dictated, from any thread.
pub fn history_changed() {
    let window = WINDOW.load(Ordering::Relaxed);
    if !window.is_null() {
        unsafe { PostMessageW(window, WM_HISTORY, 0, 0) };
    }
}

fn show_history() {
    call("history", json!(history::all()));
}

/// Shows the history again after a change from the page.
fn changed<T>(result: Result<T>) -> Option<T> {
    show_history();
    result
        .inspect_err(|err| ui::show(Overlay::Message(format!("History was not saved: {err}"))))
        .ok()
}

/// The mouse went down on the title bar: Windows moves the window from here.
fn drag() {
    let mut at = POINT::default();
    unsafe {
        // Without a button down any more the window would stick to the mouse.
        if [VK_LBUTTON, VK_RBUTTON].iter().all(|&key| GetAsyncKeyState(key as i32) >= 0) {
            return;
        }
        GetCursorPos(&mut at);
        ReleaseCapture();
        let at = (at.y << 16 | at.x & 0xffff) as LPARAM;
        let window = WINDOW.load(Ordering::Relaxed);
        PostMessageW(window, WM_NCLBUTTONDOWN, HTCAPTION as usize, at);
    }
}

/// A message from the page.
fn receive(message: &Value) {
    let value = &message["value"];
    match message["name"].as_str().unwrap_or_default() {
        "ready" => {
            refresh();
            show_history();
            let window = WINDOW.load(Ordering::Relaxed);
            unsafe {
                ShowWindow(window, SW_SHOW);
                SetForegroundWindow(window);
            }
            PAGE.with_borrow(|page| page.as_ref().map(|page| page.view.focus()));
        }
        "close" => unsafe {
            PostMessageW(WINDOW.load(Ordering::Relaxed), WM_CLOSE, 0, 0);
        },
        "minimize" => unsafe {
            ShowWindow(WINDOW.load(Ordering::Relaxed), SW_MINIMIZE);
        },
        "drag" => drag(),
        "word" => {
            let text = |name: &str| value[name].as_str().unwrap_or_default();
            if let Some(word) = Word::new(text("write"), text("heard")) {
                let index = value["index"].as_u64().map(|index| index as usize);
                change_settings(|s| match index.and_then(|index| s.words.get_mut(index)) {
                    Some(old) => *old = word,
                    None => s.words.insert(0, word),
                });
            }
        }
        "unword" => {
            let index = value.as_u64().map_or(usize::MAX, |index| index as usize);
            change_settings(|s| {
                if index < s.words.len() {
                    s.words.remove(index);
                }
            });
        }
        "history" => change_settings(|s| s.history = value == true),
        "fix" => {
            let time = value["time"].as_u64().unwrap_or_default();
            let fixed = history::fix(time, value["text"].as_str().unwrap_or_default());
            if let Some(Some(word)) = changed(fixed)
                && !settings::get().words.contains(&word)
            {
                call("suggest", json!({ "time": time, "word": word }));
            }
        }
        "delete" => {
            changed(history::delete(value.as_u64().unwrap_or_default()));
        }
        "clear" => {
            changed(history::clear());
        }
        "capture" if value == true => keys::start_capture(),
        "capture" => {
            keys::stop_capture();
        }
        "toggle" => change_settings(|s| s.toggle = value == true),
        "model" => {
            if let Some(folder) = value.as_str() {
                try_model(folder.to_owned());
            }
        }
        // Later: the dialog must not keep the page waiting for this answer.
        "pick-model" => unsafe {
            PostMessageW(WINDOW.load(Ordering::Relaxed), WM_PICK_MODEL, 0, 0);
        },
        "microphone" => {
            let id = value.as_str().filter(|id| !id.is_empty()).map(str::to_owned);
            change_settings(|s| s.microphone = id);
        }
        "spot" => {
            if let Ok(spot) = serde_json::from_value(value.clone()) {
                change_settings(|s| s.overlay = spot);
            }
        }
        "pill" => change_settings(|s| s.pill = value == true),
        "overlay-model" => change_settings(|s| s.overlay_model = value == true),
        "unload" => {
            if let Some(minutes) = value.as_u64().and_then(|m| u32::try_from(m).ok()) {
                change_settings(|s| s.unload_minutes = minutes);
            }
        }
        "startup" => {
            let result = settings::set_starts_with_windows(value == true);
            refresh();
            if let Err(err) = result {
                call("problem", json!(format!("Windows refused that: {err}")));
            }
        }
        _ => {}
    }
}

/// Shows the current settings, wherever they were changed.
pub fn refresh() {
    let Some((microphones, about_model)) = PAGE
        .with_borrow(|page| page.as_ref().map(|page| (page.microphones.clone(), page.about_model)))
    else {
        return;
    };
    let settings = settings::get();
    let model = model::chosen();
    // Folders that are gone, or on a drive that is not plugged in, are left out.
    let models: Vec<_> = settings
        .models
        .iter()
        .filter(|folder| model::Model::open(Path::new(folder)).is_some())
        .map(|folder| (folder, model::name(folder)))
        .collect();
    call(
        "show",
        json!({
            "keys": keys::names(&settings.shortcut),
            "toggle": settings.toggle,
            "microphone": settings.microphone.as_deref().unwrap_or_default(),
            "microphones": microphones,
            "model": settings.model.as_ref().filter(|_| model.is_ok()),
            "modelGone": settings.model.is_some() && model.is_err(),
            "models": models,
            "aboutModel": about_model,
            "trying": about_model == TRYING,
            "listens": model.is_ok_and(|model| model.listens()),
            "spot": settings.overlay,
            "pill": settings.pill,
            "overlayModel": settings.overlay_model,
            "unload": settings.unload_minutes,
            "startup": settings::starts_with_windows(),
            "words": settings.words,
            "history": settings.history,
        }),
    );
}

pub fn talking(on: bool) {
    call("talking", json!(on));
}

/// Height of the newest sound bar, 0 to 1.
pub fn level(bar: f32) {
    call("level", json!(bar));
}

fn call(function: &str, argument: Value) {
    PAGE.with_borrow(|page| {
        if let Some(page) = page {
            let _ = page.view.evaluate_script(&format!("window.app?.{function}({argument})"));
        }
    });
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

    use super::*;
    use crate::speech::Job;

    fn word(write: &str, heard: &str) -> Word {
        Word::new(write, heard).unwrap()
    }

    fn pump(time: Duration) {
        let end = Instant::now() + time;
        let mut msg = MSG::default();
        while Instant::now() < end {
            unsafe {
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn page(script: &str) {
        PAGE.with_borrow(|page| page.as_ref().unwrap().view.evaluate_script(script).unwrap());
        pump(Duration::from_millis(400));
    }

    fn press(key: u16) {
        let mut inputs = [keys::key_input(key, 0), keys::key_input(key, KEYEVENTF_KEYUP)];
        // As if another program sent it, or we would ignore it.
        inputs.iter_mut().for_each(|input| input.Anonymous.ki.dwExtraInfo = 0);
        unsafe { SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        pump(Duration::from_millis(400));
    }

    /// Uses the real window and keyboard hook, but its own settings folder.
    /// Set LOOK to a number of seconds to look at each state.
    #[test]
    #[ignore = "opens the real settings window"]
    fn every_setting_works_from_the_window() {
        let folder = std::env::temp_dir().join("undertone-window-test");
        let _ = std::fs::remove_dir_all(&folder);
        unsafe {
            std::env::set_var("APPDATA", &folder);
            std::env::set_var("LOCALAPPDATA", &folder);
        }
        let look = std::env::var("LOOK").ok().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let look = || pump(Duration::from_secs_f32(look));
        let (to_speech, jobs) = std::sync::mpsc::channel();
        let (to_mic, mic_keys) = std::sync::mpsc::channel();
        ui::create(to_speech).unwrap();
        keys::watch(to_mic).unwrap();

        let start = Instant::now();
        open();
        while unsafe { IsWindowVisible(WINDOW.load(Ordering::Relaxed)) } == 0 {
            pump(Duration::from_millis(5));
            assert!(start.elapsed().as_secs() < 15, "the page never got ready");
        }
        eprintln!("open after {} ms", start.elapsed().as_millis());
        pump(Duration::from_secs(1));
        look();

        let fits = || {
            let (to, from) = std::sync::mpsc::channel();
            let script = "$('settings').scrollHeight <= $('settings').clientHeight";
            PAGE.with_borrow(|page| {
                let answer = move |answer| to.send(answer).unwrap();
                page.as_ref().unwrap().view.evaluate_script_with_callback(script, answer).unwrap();
            });
            pump(Duration::from_millis(300));
            assert_eq!(from.try_recv().as_deref(), Ok("true"), "Settings has to scroll");
        };
        let tried = || {
            let start = Instant::now();
            while PAGE.with_borrow(|page| page.as_ref().unwrap().about_model == TRYING) {
                pump(Duration::from_millis(20));
                assert!(start.elapsed().as_secs() < 60, "the model never got ready");
            }
            pump(Duration::from_millis(300));
        };
        let about = || PAGE.with_borrow(|page| page.as_ref().unwrap().about_model);
        let escape = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(2500));
            for flags in [0, KEYEVENTF_KEYUP] {
                let mut input = keys::key_input(VK_ESCAPE, flags);
                input.Anonymous.ki.dwExtraInfo = 0;
                unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
            }
        });
        page("$('setup-pick').click()");
        pump(Duration::from_secs(3));
        escape.join().unwrap();
        assert_eq!((settings::get().model, about()), (None, ""), "cancelled");
        let models = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/models"));
        add_models(&folder);
        assert_eq!(about(), "No model found in that folder");
        pump(Duration::from_millis(300));
        look();
        let broken = folder.join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        for file in ["encoder.onnx", "decoder.onnx", "tokens.txt"] {
            std::fs::write(broken.join(file), "").unwrap();
        }
        add_models(&broken);
        look();
        tried();
        assert_eq!((settings::get().model, about()), (None, "That model does not work here."));
        fits();
        look();
        add_models(models);
        assert!(settings::get().models.len() > 1 && settings::get().model.is_none());
        pump(Duration::from_millis(300));
        look();
        page("$('model').value = [...$('model').options].find(o => /moonshine/.test(o.value)).value; $('model').onchange({ target: $('model') })");
        tried();
        assert!(settings::get().model.unwrap().contains("moonshine"));
        assert!(matches!(jobs.try_recv(), Ok(Job::Settings)));
        look();

        page("document.querySelector('[name=toggle][value=\"1\"]').click()");

        page("$('unload').value = 15; $('unload').onchange({ target: $('unload') })");
        assert!(matches!(jobs.try_recv(), Ok(Job::Settings)));
        page("$('microphone').selectedIndex = 1; $('microphone').onchange({ target: $('microphone') })");
        page("$('spot').value = 'top'; $('spot').onchange({ target: $('spot') })");
        page("document.querySelector('[name=pill][value=\"1\"]').click()");
        page("$('overlay-model').click()");
        let chosen = settings::get();
        assert_eq!((chosen.overlay, chosen.pill, chosen.overlay_model), (settings::Spot::Top, true, false));
        assert!(chosen.toggle);
        assert_eq!(chosen.unload_minutes, 15);
        assert!(chosen.microphone.is_some(), "no microphone in the list");
        fits();
        about_model("That model took too long to load.");
        pump(Duration::from_millis(300));
        fits();
        about_model("");
        look();

        page("$('change').click()");
        look();
        page("document.activeElement.blur()");
        press(VK_A);
        assert_eq!(settings::get().shortcut, [VK_RCONTROL as u8], "A is needed for typing");
        look();
        page("$('change').click()");
        press(VK_ESCAPE);
        assert_eq!(settings::get().shortcut, [VK_RCONTROL as u8]);
        page("$('change').click()");
        press(VK_F24);
        assert_eq!(settings::get().shortcut, [VK_F24 as u8]);

        press(VK_F24);
        assert!(matches!(mic_keys.try_recv(), Ok(mic::Key::Down)), "tap starts");
        press(VK_F24);
        assert!(matches!(mic_keys.try_recv(), Ok(mic::Key::Up)), "tap stops");

        change_settings(|s| s.shortcut = vec![VK_LCONTROL as u8, VK_LMENU as u8, VK_D as u8]);
        talking(true);
        for i in 0..16 {
            level((i as f32 * 0.9).sin().abs());
        }
        look();
        talking(false);

        let before = settings::starts_with_windows();
        assert!(!before, "a test build is never registered");
        page("$('startup').click()");
        let after = settings::starts_with_windows();
        page("$('startup').click()");
        assert!(after && !settings::starts_with_windows());

        let write = |write: &str, heard: &str| {
            page(&format!("$('write').value = '{write}'; $('heard').value = '{heard}'"));
            page("$('word-save').click()");
        };
        page("$('tab-words').click()");
        page("$('write').focus()");
        // The page is a browser, so this is how Discord and others answer. Not from this thread,
        // which has to answer.
        let finder = std::thread::spawn(|| crate::caret::Finder::new().find());
        pump(Duration::from_secs(1));
        let caret = finder.join().unwrap().expect("a browser says where its cursor is");
        eprintln!("cursor in the page: {} {} to {}", caret.left, caret.top, caret.bottom);
        let mut area = RECT::default();
        unsafe { GetWindowRect(WINDOW.load(Ordering::Relaxed), &mut area) };
        assert!((60..200).contains(&(caret.top - area.top)) && caret.left - area.left < 100);
        look();
        write("Siobhan", "");
        write("Quillkey", "quill lakey");
        write("  ", "nothing");
        assert_eq!(settings::get().words, [word("Quillkey", "quill lakey"), word("Siobhan", "")]);
        look();
        page("document.querySelectorAll('[aria-label=\"Change Siobhan\"]')[0].click()");
        look();
        write("Siobh\u{e1}n", "shiv on");
        assert_eq!(settings::get().words[1], word("Siobh\u{e1}n", "shiv on"));
        page("document.querySelectorAll('[aria-label=\"Delete Quillkey\"]')[0].click()");
        assert_eq!(settings::get().words, [word("Siobh\u{e1}n", "shiv on")]);

        page("$('tab-history').click()");
        look();
        for text in [
            "Please send the report to the team before lunch.",
            "Hola, ¿qué tal? Nos vemos mañana.",
            "I pushed the change to git hub, and the tests are running now. If they pass I will merge it this afternoon and tell everyone.",
        ] {
            history::add(text.into()).unwrap();
            history_changed();
        }
        pump(Duration::from_millis(300));
        look();
        page("$('search').value = 'QUE'; $('search').oninput()");
        page("document.querySelectorAll('#said .row').length === 1 && document.querySelector('#said [aria-label=Delete]').click()");
        page("$('search').value = ''; $('search').oninput()");
        assert_eq!(history::all().len(), 2, "search finds one, and it is deleted");
        page("document.querySelector('#said [aria-label=Correct]').click()");
        look();
        page("const area = document.querySelector('#said textarea'); area.value = area.value.replace('git hub', 'GitHub')");
        page("document.querySelector('#said .main').click()");
        assert!(history::all()[1].text.contains("to GitHub, and"));
        assert_eq!(settings::get().words.len(), 1, "never added without asking");
        look();
        page("document.querySelector('#said .offer .main').click()");
        assert_eq!(settings::get().words[0], word("GitHub", "git hub"));
        page("$('clear').click()");
        assert_eq!(history::all().len(), 2, "asks first");
        look();
        page("$('clear-yes').click()");
        assert!(history::all().is_empty());
        page("$('keep').click()");
        assert!(!settings::get().history);
        look();

        let place = || {
            let mut rect = RECT::default();
            unsafe { GetWindowRect(WINDOW.load(Ordering::Relaxed), &mut rect) };
            (rect.left, rect.top)
        };
        let before = place();
        // From another thread: Windows holds this one while the window moves.
        let mouse = std::thread::spawn(move || unsafe {
            let mut old = POINT::default();
            GetCursorPos(&mut old);
            let button = |flags| {
                let mut input = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
                input.Anonymous.mi.dwFlags = flags;
                SendInput(1, &input, size_of::<INPUT>() as i32);
                std::thread::sleep(Duration::from_millis(300));
            };
            SetCursorPos(before.0 + 320, before.1 + 24);
            button(MOUSEEVENTF_LEFTDOWN);
            for step in 1..=10 {
                SetCursorPos(before.0 + 320 + 6 * step, before.1 + 24 + 4 * step);
                std::thread::sleep(Duration::from_millis(20));
            }
            button(MOUSEEVENTF_LEFTUP);
            SetCursorPos(old.x, old.y);
        });
        pump(Duration::from_millis(1500));
        mouse.join().unwrap();
        let after = place();
        assert!((after.0 - before.0 - 60).abs() < 12 && (after.1 - before.1 - 40).abs() < 12, "dragged from {before:?} to {after:?}");
        look();

        page("$('minimize').click()");
        assert_ne!(unsafe { IsIconic(WINDOW.load(Ordering::Relaxed)) }, 0);
        open();
        pump(Duration::from_millis(400));
        assert_eq!(unsafe { IsIconic(WINDOW.load(Ordering::Relaxed)) }, 0);

        let saved = std::fs::read_to_string(folder.join("undertone/settings.json")).unwrap();
        assert_eq!(serde_json::from_str::<settings::Settings>(&saved).unwrap(), settings::get());

        page("dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))");
        assert!(WINDOW.load(Ordering::Relaxed).is_null(), "Esc closes it");
        open();
        pump(Duration::from_secs(1));
        assert!(!WINDOW.load(Ordering::Relaxed).is_null(), "opens a second time");
        unsafe { DestroyWindow(WINDOW.load(Ordering::Relaxed)) };
        pump(Duration::from_millis(300));
        look();
        look();
    }
}

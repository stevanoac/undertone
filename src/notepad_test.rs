//! Types into a real Notepad and reads the text back. Leave the keyboard alone while it runs:
//! `cargo test --release notepad_gets -- --ignored --nocapture`

use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    KEYEVENTF_KEYUP, VK_CONTROL, keybd_event,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW, SendMessageW, WM_GETTEXT,
    WM_GETTEXTLENGTH,
};

use crate::history::Entry;
use crate::speech::{self, Job};
use crate::words::Word;
use crate::settings;

const FILE: &str = "undertone-typing-test";
const SENTENCES: [&str; 10] = [
    "Hola, ¿cómo estás? ",
    "Okay, so I just edited a video and I really enjoyed it. I will be watching it later tonight. ",
    "Mañana iré al cine con José, ¡qué emoción! ",
    "Is everything okay now? ",
    "The bookkeeper will need three free balloons, all wrapped in yellow. ",
    "El pingüino comió piñas en Perú. ",
    "Ask not what your country can do for you, ask what you can do for your country. ",
    "I'll be there at 10:30, it's 100% fine (don't worry). ",
    "Hmm... aaaaaaaaaa, zzzzzzzzzz. ",
    "¿Dónde está la biblioteca? Está allí, a la derecha. ",
];

/// The edit box of our own Notepad tab, or None when any other window is in front.
fn our_notepad() -> Option<HWND> {
    unsafe {
        let window = GetForegroundWindow();
        let mut title = [0u16; 256];
        let len = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
        if !String::from_utf16_lossy(&title[..len as usize]).contains(FILE) {
            return None;
        }
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let thread = GetWindowThreadProcessId(window, std::ptr::null_mut());
        (GetGUIThreadInfo(thread, &mut info) != 0 && !info.hwndFocus.is_null())
            .then_some(info.hwndFocus)
    }
}

fn read(edit: HWND) -> String {
    unsafe {
        let len = SendMessageW(edit, WM_GETTEXTLENGTH, 0, 0) as usize;
        let mut text = vec![0u16; len + 1];
        let got = SendMessageW(edit, WM_GETTEXT, text.len(), text.as_mut_ptr() as isize) as usize;
        String::from_utf16_lossy(&text[..got])
    }
}

/// Waits until the text has stopped changing.
fn settled(edit: HWND) -> String {
    let mut last = read(edit);
    loop {
        sleep(Duration::from_millis(150));
        let now = read(edit);
        if now == last {
            return now;
        }
        last = now;
    }
}

fn ctrl(key: u8) {
    assert!(our_notepad().is_some(), "another window came to the front");
    unsafe {
        keybd_event(VK_CONTROL as u8, 0, 0, 0);
        keybd_event(key, 0, 0, 0);
        keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_CONTROL as u8, 0, KEYEVENTF_KEYUP, 0);
    }
    sleep(Duration::from_millis(700));
}

/// The file, and the edit box with it.
#[allow(clippy::zombie_processes)]
fn open_notepad() -> (PathBuf, HWND) {
    let file = std::env::temp_dir().join(format!("{FILE}.txt"));
    // A stopped run leaves its tab open, and changing the file under it makes Notepad ask about it.
    if !file.exists() {
        std::fs::write(&file, "").unwrap();
    }
    Command::new("notepad.exe").arg(&file).spawn().unwrap();

    let started = Instant::now();
    let edit = loop {
        if let Some(edit) = our_notepad() {
            break edit;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "Notepad did not come to the front");
        sleep(Duration::from_millis(100));
    };
    sleep(Duration::from_millis(500));
    (file, edit)
}

/// Saves, so closing the tab does not ask anything.
fn close(file: &Path) {
    ctrl(b'S');
    ctrl(b'W');
    let _ = std::fs::remove_file(file);
}

/// Handles messages for the overlay, for some milliseconds.
fn wait(time: u64) {
    let end = Instant::now() + Duration::from_millis(time);
    let mut msg = MSG::default();
    while Instant::now() < end {
        unsafe {
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        sleep(Duration::from_millis(5));
    }
}

/// Makes the pictures for docs/demo.gif, in the folder in LOOKS. The loudness is from a real
/// recording, the text is set here.
#[test]
#[ignore = "records a real Notepad window"]
fn record_the_demo() {
    use crate::ui::{self, Overlay};
    let looks = PathBuf::from(std::env::var_os("LOOKS").unwrap());
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        std::env::set_var("APPDATA", std::env::temp_dir().join("undertone-demo"));
    }
    let models = concat!(env!("CARGO_MANIFEST_DIR"), "/models/sherpa-onnx-nemo-parakeet-tdt-0.6b-");
    settings::change(|s| s.model = Some(format!("{models}v2-int8"))).unwrap();
    let wave = sherpa_onnx::Wave::read(&format!("{models}ultra-int8/test_wavs/en.wav")).unwrap();
    let loudness: Vec<f32> = wave
        .samples()
        .chunks(wave.sample_rate() as usize / 20)
        .take(44)
        .map(|part| (part.iter().map(|s| s * s).sum::<f32>() / part.len() as f32).sqrt())
        .collect();

    let (file, _) = open_notepad();
    let caret = std::thread::spawn(|| crate::caret::Finder::new().find()).join().unwrap().unwrap();
    let mut area = RECT::default();
    unsafe { GetWindowRect(GetForegroundWindow(), &mut area) };
    let left = area.left + 10;
    let area = RECT {
        left,
        top: caret.top,
        right: (left + 1040).min(area.right - 30),
        bottom: caret.bottom + 90,
    };
    ui::create(std::sync::mpsc::channel().0).unwrap();
    let mut number = 0;
    let mut frames = |count: usize| {
        for _ in 0..count {
            wait(50);
            crate::draw::tests::save_screen(&looks.join(format!("demo-{number:03}.bmp")), area);
            number += 1;
        }
    };
    frames(12);
    ui::show(Overlay::Listening);
    for level in loudness {
        ui::show(Overlay::Level(level));
        frames(1);
    }
    ui::show(Overlay::Working);
    frames(10);
    let text = "Ask not what your country can do for you. ";
    super::paste::paste_text(text).unwrap();
    ui::show(Overlay::Done);
    frames(36);
    close(&file);
}

#[test]
#[ignore = "types into a real Notepad window"]
fn notepad_gets_the_exact_text() {
    let (file, edit) = open_notepad();
    let mut before = read(edit);
    let mut wrong = 0;
    for sentence in SENTENCES.iter().cycle().take(50) {
        assert_eq!(our_notepad(), Some(edit), "another window came to the front");
        super::paste::paste_text(sentence).unwrap();
        let after = settled(edit);
        let got = after.strip_prefix(&before).unwrap_or(&after);
        if got != *sentence {
            wrong += 1;
            println!("wanted {sentence:?}\n   got {got:?}");
        }
        before = after;
    }

    let finder = std::thread::spawn(|| crate::caret::Finder::new().find());
    let caret = finder.join().unwrap().expect("Notepad says where its cursor is");
    let heard = dictate();
    let overlay = follow_the_cursor();
    let after = settled(edit);

    close(&file);
    println!("{wrong} of 50 sentences were wrong");
    println!("cursor at {} {} to {}", caret.left, caret.top, caret.bottom);
    let (overlay, after_text) = overlay;
    println!("overlay at {} {}, cursor then {} {}", overlay.left, overlay.top, after_text.left, after_text.bottom);
    assert!((overlay.top - after_text.bottom).abs() < 12 || (after_text.top - overlay.bottom).abs() < 12);
    assert!(overlay.left < after_text.left && after_text.left < overlay.right);
    assert_eq!(wrong, 0);
    assert_eq!(after.strip_prefix(&before), Some(format!("{heard} ").as_str()));
    let nation = "ask not what your nation can do for you";
    assert!(heard.to_lowercase().starts_with(nation), "{heard}");
}

/// Shows the overlay next to the cursor in Notepad. Saves pictures of it to the folder in LOOKS.
fn follow_the_cursor() -> (RECT, RECT) {
    use crate::ui::{self, Overlay};
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    ui::create(std::sync::mpsc::channel().0).unwrap();
    let picture = |name: &str| {
        if let (Some(folder), Some(at)) = (std::env::var_os("LOOKS"), ui::tests::place()) {
            let area = RECT { left: at.left - 60, top: at.top - 60, right: at.right + 60, bottom: at.bottom + 40 };
            let file = Path::new(&folder).join(format!("notepad-{name}.bmp"));
            crate::draw::tests::save_screen(&file, area);
        }
    };
    ui::show(Overlay::Listening);
    for i in 0..20 {
        ui::show(Overlay::Level(0.1 * (i as f32 * 0.9).sin().powi(4)));
        wait(50);
    }
    picture("listening");
    let overlay = ui::tests::place().expect("the overlay shows");
    let caret = std::thread::spawn(|| crate::caret::Finder::new().find()).join().unwrap();
    ui::show(Overlay::Working);
    wait(500);
    picture("writing");
    ui::show(Overlay::Done);
    wait(400);
    assert!(ui::tests::place().is_none(), "the overlay closes");
    (overlay, caret.unwrap())
}

/// Sends a recording the way the microphone does, and gives what the history file says.
fn dictate() -> String {
    let folder = std::env::temp_dir().join("undertone-dictation-test");
    let _ = std::fs::remove_dir_all(&folder);
    // Nothing has read the settings yet in this test.
    unsafe { std::env::set_var("APPDATA", &folder) };
    let word = Word::new("nation", "country").unwrap();
    let model = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/models/sherpa-onnx-nemo-parakeet-tdt-0.6b-ultra-int8"
    );
    settings::change(|settings| {
        settings.words = vec![word];
        settings.model = Some(model.into());
    })
    .unwrap();
    let wave = sherpa_onnx::Wave::read(&format!("{model}/test_wavs/en.wav")).unwrap();
    let (sender, jobs) = std::sync::mpsc::channel();
    sender.send(Job::Warm).unwrap();
    sender.send(Job::Audio(wave.sample_rate(), wave.samples().to_vec())).unwrap();
    sender.send(Job::Finish).unwrap();
    drop(sender);
    speech::run(|| None, jobs);

    let saved = std::fs::read(folder.join("undertone/history.json")).expect("a history file");
    let entries: Vec<Entry> = serde_json::from_slice(&saved).unwrap();
    assert_eq!(entries.len(), 1);
    entries[0].text.clone()
}

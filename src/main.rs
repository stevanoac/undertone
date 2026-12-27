//! Hold the shortcut and speak: each phrase is typed at the cursor when you pause or let go.
//! Lives in the tray, with its settings behind the icon.
//! `undertone a.wav b.wav` transcribes files instead and prints timings. A model's folder can
//! come first, otherwise it uses the one from the settings.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod caret;
mod draw;
mod history;
mod keys;
mod mic;
mod model;
mod paste;
mod settings;
mod speech;
mod ui;
mod window;
mod words;

use std::error::Error;
use std::path::Path;
use std::sync::mpsc::channel;

use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

use settings::Settings;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Saves a change and applies it everywhere at once. Only for the main thread.
fn change_settings(edit: impl FnOnce(&mut Settings)) {
    if let Err(err) = settings::change(edit) {
        ui::show(ui::Overlay::Message(format!("Your settings were not saved: {err}")));
    }
    keys::configure();
    ui::settings_changed();
    window::refresh();
}

fn run() -> Result<()> {
    ui::only_instance()?;
    // A crash in the background must not leave a tray icon that does nothing.
    std::panic::set_hook(Box::new(|panic| {
        ui::fatal(&format!(
            "Undertone ran into a problem and has to close. You can start it again.\n\nDetails: {panic}"
        ));
        std::process::exit(1);
    }));
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

    let (keys_in, keys) = channel();
    let (jobs_in, jobs) = channel();
    ui::create(jobs_in.clone())?;
    std::thread::spawn(move || speech::run(|| settings::get().unload_after(), jobs));
    std::thread::spawn(move || mic::run(keys, jobs_in));
    keys::watch(keys_in)
        .map_err(|err| format!("Undertone cannot see the keyboard, so it cannot start.\n\nDetails: {err}"))?;
    if model::chosen().is_err() {
        window::open();
    }
    ui::run();
    Ok(())
}

fn main() {
    let mut files: Vec<String> = std::env::args().skip(1).collect();
    let result = if files.is_empty() {
        run().inspect_err(|err| ui::fatal(&err.to_string()))
    } else if files[0] == "--check" {
        speech::check(files.get(1).map_or("", String::as_str))
    } else {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        let is_folder = Path::new(&files[0]).is_dir();
        let folder = if is_folder { Some(files.remove(0)) } else { settings::get().model };
        speech::transcribe_files(folder, &files).inspect_err(|err| eprintln!("{err}"))
    };
    if result.is_err() {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod notepad_test;

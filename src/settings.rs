//! The user's choices, kept in %APPDATA%\undertone\settings.json.

use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RCONTROL;
use windows_sys::w;

use crate::words::Word;
use crate::{Result, keys};

/// Where the overlay shows up.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Spot {
    /// Next to the blinking text cursor, or at the bottom when an app does not say where it is.
    Cursor,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Virtual key codes that have to be down together.
    pub shortcut: Vec<u8>,
    /// Press once to start and again to stop, instead of holding.
    pub toggle: bool,
    /// None follows the Windows default.
    pub microphone: Option<String>,
    /// Folder of the speech model in use.
    pub model: Option<String>,
    /// Folders to choose from.
    pub models: Vec<String>,
    /// Minutes without use before the model leaves memory, 0 for never.
    pub unload_minutes: u32,
    pub words: Vec<Word>,
    /// Whether to keep what was dictated.
    pub history: bool,
    pub overlay: Spot,
    /// Fully round ends for the overlay.
    pub pill: bool,
    /// Whether the overlay names the model.
    pub overlay_model: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shortcut: vec![VK_RCONTROL as u8],
            toggle: false,
            microphone: None,
            model: None,
            models: Vec::new(),
            unload_minutes: 5,
            words: Vec::new(),
            history: true,
            overlay: Spot::Cursor,
            pill: false,
            overlay_model: true,
        }
    }
}

impl Settings {
    /// Adds folders to choose from.
    pub fn add_models(&mut self, folders: Vec<String>) {
        for folder in folders {
            if !self.models.contains(&folder) {
                self.models.push(folder);
            }
        }
    }

    pub fn unload_after(&self) -> Option<Duration> {
        (self.unload_minutes > 0).then(|| Duration::from_secs(self.unload_minutes as u64 * 60))
    }
}

static CURRENT: LazyLock<Mutex<Settings>> = LazyLock::new(|| Mutex::new(load(&file())));

pub fn get() -> Settings {
    CURRENT.lock().unwrap().clone()
}

/// The change holds for this session even when saving it fails.
pub fn change(edit: impl FnOnce(&mut Settings)) -> Result<()> {
    let mut settings = CURRENT.lock().unwrap();
    edit(&mut settings);
    save(&*settings, &file())
}

fn file() -> PathBuf {
    folder("APPDATA").join("settings.json")
}

pub fn folder(variable: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(variable).unwrap_or_default()).join("undertone")
}

/// None for a missing or damaged file. A damaged one is set aside, or the next save would
/// overwrite it.
pub fn read<T: DeserializeOwned>(file: &Path) -> Option<T> {
    let json = std::fs::read(file).ok()?;
    let value = serde_json::from_slice(&json).ok();
    if value.is_none() {
        let _ = std::fs::rename(file, file.with_extension("damaged"));
    }
    value
}

fn load(file: &Path) -> Settings {
    let mut settings: Settings = read(file).unwrap_or_default();
    // A bad shortcut could block normal typing.
    if keys::problem(&settings.shortcut).is_some() {
        settings.shortcut = Settings::default().shortcut;
    }
    settings
}

pub fn save<T: Serialize>(value: &T, file: &Path) -> Result<()> {
    std::fs::create_dir_all(file.parent().ok_or("no settings folder")?)?;
    // Written next to it first, so a crash halfway cannot damage the old one.
    let new = file.with_extension("new");
    std::fs::write(&new, serde_json::to_vec_pretty(value)?)?;
    Ok(std::fs::rename(new, file)?)
}

const RUN: windows_sys::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
/// Where Task Manager notes which of them the user switched off there.
const APPROVED: windows_sys::core::PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: windows_sys::core::PCWSTR = w!("Undertone");

fn startup_command() -> Result<Vec<u16>> {
    let exe = std::env::current_exe()?;
    Ok(format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect())
}

/// Windows itself is asked, because the user can also change this in Task Manager.
pub fn starts_with_windows() -> bool {
    let mut value = [0u16; 1024];
    let mut size = size_of_val(&value) as u32;
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0;
    let mut approved = [0u8; 12];
    let mut size = approved.len() as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            APPROVED,
            NAME,
            RRF_RT_REG_BINARY,
            null_mut(),
            approved.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let switched_off = approved[0] & 1 == 1;
    found && !switched_off && startup_command().is_ok_and(|command| value.starts_with(&command))
}

pub fn set_starts_with_windows(on: bool) -> Result<()> {
    let error = if on {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, NAME) };
        let command = startup_command()?;
        let size = size_of_val(&command[..]) as u32;
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ, command.as_ptr().cast(), size)
        }
    } else {
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) } {
            ERROR_FILE_NOT_FOUND => 0,
            error => error,
        }
    };
    if error == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(error as i32).into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_restart_and_a_damaged_file() {
        let folder = std::env::temp_dir().join(format!("undertone-{}", std::process::id()));
        let file = folder.join("settings.json");
        assert_eq!(load(&file), Settings::default());

        let changed = Settings {
            shortcut: vec![0xa2, 0xa4, b'D'],
            toggle: true,
            microphone: Some("wasapi:mic".into()),
            model: Some("D:\\Modelos\\español".into()),
            models: vec!["D:\\Modelos\\español".into()],
            unload_minutes: 0,
            words: vec![Word { write: "Peña".into(), heard: "pena".into() }],
            history: false,
            overlay: Spot::Top,
            pill: true,
            overlay_model: false,
        };
        save(&changed, &file).unwrap();
        save(&changed, &file).unwrap();
        assert_eq!(load(&file), changed);

        std::fs::write(&file, r#"{"toggle": true}"#).unwrap();
        assert_eq!(load(&file), Settings { toggle: true, ..Default::default() });
        std::fs::write(&file, r#"{"shortcut": [65]}"#).unwrap();
        assert_eq!(load(&file), Settings::default());
        std::fs::write(&file, "{ broken").unwrap();
        assert_eq!(load(&file), Settings::default());
        assert!(folder.join("settings.damaged").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}

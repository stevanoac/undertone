//! The last dictations, text only, kept next to the settings.

use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::settings::{folder, read, save};
use crate::words::{Word, suggest};
use crate::{Result, speech};

const MOST: usize = 500;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Milliseconds since 1970, different for each entry.
    pub time: u64,
    pub text: String,
}

/// Oldest first.
static ENTRIES: LazyLock<Mutex<Vec<Entry>>> = LazyLock::new(|| Mutex::new(read(&file()).unwrap_or_default()));

fn file() -> PathBuf {
    folder("APPDATA").join("history.json")
}

fn change<T>(edit: impl FnOnce(&mut Vec<Entry>) -> T) -> Result<T> {
    let mut entries = ENTRIES.lock().unwrap();
    let result = edit(&mut entries);
    save(&*entries, &file())?;
    Ok(result)
}

pub fn all() -> Vec<Entry> {
    ENTRIES.lock().unwrap().clone()
}

pub fn add(text: String) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    change(|entries| push(entries, now, text))
}

fn push(entries: &mut Vec<Entry>, now: u64, text: String) {
    let time = entries.last().map_or(now, |last| now.max(last.time + 1));
    entries.push(Entry { time, text });
    entries.drain(..entries.len().saturating_sub(MOST));
}

/// Corrects an entry. Gives the word that would have avoided the mistake.
pub fn fix(time: u64, text: &str) -> Result<Option<Word>> {
    let text = speech::clean(text);
    if text.is_empty() {
        return Ok(None);
    }
    change(|entries| {
        let entry = entries.iter_mut().find(|entry| entry.time == time)?;
        let old = std::mem::replace(&mut entry.text, text);
        suggest(&old, &entry.text)
    })
}

pub fn delete(time: u64) -> Result<()> {
    change(|entries| entries.retain(|entry| entry.time != time))
}

pub fn clear() -> Result<()> {
    change(Vec::clear)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_with_a_time_for_each() {
        let mut entries = Vec::new();
        // The clock can stand still or go back.
        for i in 0..MOST + 3 {
            push(&mut entries, 1000 - i as u64, i.to_string());
        }
        assert_eq!(entries.len(), MOST);
        assert_eq!((entries[0].text.as_str(), entries[MOST - 1].text.as_str()), ("3", "502"));
        assert!(entries.windows(2).all(|pair| pair[0].time < pair[1].time));
    }
}

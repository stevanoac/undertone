//! Turns recorded phrases into text and puts them at the cursor.

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use sherpa_onnx::{OfflineRecognizer, Wave};

use crate::mic::Phrases;
use crate::model::Model;
use crate::paste::paste_text;
use crate::ui::{self, Overlay};
use crate::{Result, history, settings, window, words};

pub enum Job {
    /// The key went down, so the model is about to be needed.
    Warm,
    /// Sample rate and audio of one phrase.
    Audio(i32, Vec<f32>),
    /// The key was released and all its phrases were sent.
    Finish,
    /// The settings changed.
    Settings,
}

/// The model's folder, and whether it listens for the user's words.
type Kind = (Option<String>, bool);

fn wanted() -> Kind {
    let settings = settings::get();
    let has_words = !words::hints(&settings.words).is_empty();
    let listens = |folder: &String| Model::open(Path::new(folder)).is_some_and(|m| m.listens());
    let listen = has_words && settings.model.as_ref().is_some_and(listens);
    (settings.model, listen)
}

/// `unload_after` gives how long to keep an unused model.
pub fn run(unload_after: impl Fn() -> Option<Duration>, jobs: Receiver<Job>) {
    let mut model = None;
    let mut kind = wanted();
    loop {
        let job = if let Some(time) = unload_after().filter(|_| model.is_some()) {
            match jobs.recv_timeout(time) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    model = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        match job {
            Job::Settings => {
                if wanted() != kind {
                    model = None;
                }
                continue;
            }
            Job::Finish => {
                ui::show(Overlay::Done);
                continue;
            }
            Job::Warm | Job::Audio(..) => {}
        }
        if model.is_none() {
            kind = wanted();
            match load(&kind) {
                Ok(loaded) => model = Some(loaded),
                Err(err) => ui::show(Overlay::Message(err.to_string())),
            }
        }
        if let (Job::Audio(rate, audio), Some(model)) = (job, &model) {
            let settings = settings::get();
            let hints = if kind.1 { words::hints(&settings.words) } else { String::new() };
            let text = transcribe(model, &hints, rate, &audio);
            if is_wrong_language(&text) {
                ui::show(Overlay::Message("Heard another language, please repeat".into()));
            } else if !text.is_empty() {
                let text = words::apply(&settings.words, &text);
                if let Err(err) = paste_text(&format!("{text} ")) {
                    let rescue = if settings.history { " The text is in History." } else { "" };
                    ui::show(Overlay::Message(format!("Not typed: {err}.{rescue}")));
                }
                if settings.history {
                    if let Err(err) = history::add(text) {
                        ui::show(Overlay::Message(format!("Not saved in History: {err}")));
                    }
                    window::history_changed();
                }
            }
        }
    }
}

/// Prints the text of each phrase in the files, with timings.
pub fn transcribe_files(folder: Option<String>, files: &[String]) -> Result<()> {
    let model = load(&(folder, false))?;
    for file in files {
        let wave = Wave::read(file).ok_or_else(|| format!("could not read {file}"))?;
        let mut splitter = Phrases::new(wave.sample_rate());
        let mut phrases = splitter.push(wave.samples());
        phrases.extend(splitter.finish());
        for phrase in phrases {
            let started = Instant::now();
            let text = transcribe(&model, "", wave.sample_rate(), &phrase);
            let seconds = phrase.len() as f32 / wave.sample_rate() as f32;
            println!("[{seconds:.1}s audio, {} ms] {text}", started.elapsed().as_millis());
        }
    }
    Ok(())
}

fn load((folder, listen): &Kind) -> Result<OfflineRecognizer> {
    let model = match folder {
        Some(folder) => Model::open(Path::new(folder)),
        None => None,
    };
    let model = model.ok_or("Choose a speech model in Settings first.")?;
    Ok(model.load(*listen).ok_or("The speech model did not load. Is your PC low on memory?")?)
}

/// Whether the model in this folder works at all, see model::try_out.
pub fn check(folder: &str) -> Result<()> {
    let model = load(&(Some(folder.into()), false))?;
    let hum: Vec<f32> = (0..16000).map(|i| (i as f32 * 0.1).sin() * 0.01).collect();
    transcribe(&model, "", 16000, &hum);
    Ok(())
}
fn transcribe(model: &OfflineRecognizer, hints: &str, rate: i32, samples: &[f32]) -> String {
    let stream = if hints.is_empty() {
        model.create_stream()
    } else {
        model.create_stream_with_hotwords(hints)
    };
    stream.accept_waveform(rate, samples);
    model.decode(&stream);
    stream.get_result().map(|r| clean(&r.text)).unwrap_or_default()
}

/// One line of text: a newline would press Enter and send a Discord message.
pub fn clean(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .replace("¿ ", "¿")
        .replace("¡ ", "¡")
}

/// Greek or Cyrillic letters: the model mistook English or Spanish for another language.
fn is_wrong_language(text: &str) -> bool {
    text.contains(|c| matches!(c, '\u{370}'..='\u{52f}'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENGLISH: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8";
    const SPANISH: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-ultra-int8";
    const MOONSHINE: &str = "sherpa-onnx-moonshine-base-en-quantized-2026-02-27";

    fn kind(name: &str, listen: bool) -> Kind {
        (Some(format!("{}/models/{name}", env!("CARGO_MANIFEST_DIR"))), listen)
    }

    fn wave(name: &str) -> Wave {
        let folder = kind(SPANISH, false).0.unwrap();
        Wave::read(&format!("{folder}/test_wavs/{name}.wav")).unwrap()
    }

    #[test]
    fn typed_text_never_contains_enter() {
        assert_eq!(clean(" Hola,\r\n¿qué\ttal?\n"), "Hola, ¿qué tal?");
        assert_eq!(clean(" \n"), "");
    }

    #[test]
    fn spanish_opening_marks_touch_the_next_word() {
        assert_eq!(clean("Hola, ¿ cómo estás? ¡ Bien!"), "Hola, ¿cómo estás? ¡Bien!");
    }

    #[test]
    fn only_english_and_spanish_letters_are_typed() {
        assert!(is_wrong_language("Бей как"));
        assert!(!is_wrong_language("¿Qué tal, pingüino? Mañana, it's fine."));
    }

    #[test]
    #[ignore = "loads the real model"]
    fn a_pause_gives_two_complete_phrases() {
        let (english, spanish) = (wave("en"), wave("es"));
        let model = load(&kind(SPANISH, false)).unwrap();

        let mut splitter = Phrases::new(english.sample_rate());
        let mut phrases = splitter.push(english.samples());
        phrases.extend(splitter.push(&vec![0.0; english.sample_rate() as usize]));
        phrases.extend(splitter.push(english.samples()));
        phrases.extend(splitter.finish());
        let text = "Ask not what your country can do for you, ask what you can do for your country.";
        let heard: Vec<_> =
            phrases.iter().map(|p| transcribe(&model, "", english.sample_rate(), p)).collect();
        assert_eq!(heard, [text, text]);

        let mut splitter = Phrases::new(spanish.sample_rate());
        let mut phrases = splitter.push(spanish.samples());
        phrases.extend(splitter.finish());
        let heard: Vec<_> =
            phrases.iter().map(|p| transcribe(&model, "", spanish.sample_rate(), p)).collect();
        assert!(heard.join(" ").to_lowercase().contains("qué puedes hacer por tu país"), "{heard:?}");
    }

    #[test]
    #[ignore = "loads the real model"]
    fn hints_work_with_both_models() {
        for name in [ENGLISH, SPANISH] {
            let model = load(&kind(name, true)).unwrap();
            let wave = wave("en");
            let heard = |hints| transcribe(&model, hints, wave.sample_rate(), wave.samples());
            let plain = heard("");
            assert!(plain.contains("what your country can do for you"), "{plain}");
            assert_eq!(heard("Siobhan/Dr. O'Neil-Peña/Quillkey"), plain);
        }
    }

    #[test]
    #[ignore = "loads the real model"]
    fn moonshine_handles_long_and_empty_audio() {
        let wave = wave("en");
        let model = load(&kind(MOONSHINE, false)).unwrap();
        // As long as the longest phrase, see MAX_PHRASE in mic.rs.
        let mut long = wave.samples().repeat(4);
        long.truncate(18 * wave.sample_rate() as usize);
        let heard = transcribe(&model, "", wave.sample_rate(), &long).to_lowercase();
        assert!(heard.matches("ask not what your country").count() >= 3, "{heard}");
        let noise: Vec<f32> = (0..32000).map(|i| (i as f32 * 1.7).sin() * 0.003).collect();
        let heard = transcribe(&model, "", 16000, &noise);
        assert!(heard.len() < 20, "{heard}");
    }

    /// Watch the memory of the test process while this runs.
    #[test]
    #[ignore = "loads the real model"]
    fn the_model_unloads_when_idle_and_comes_back() {
        let folder = std::env::temp_dir().join("undertone-unload-test");
        // No other test with a real model reads the settings.
        unsafe { std::env::set_var("APPDATA", &folder) };
        settings::change(|s| s.model = kind(ENGLISH, false).0).unwrap();
        let (sender, jobs) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || run(|| Some(Duration::from_secs(4)), jobs));
        for _ in 0..2 {
            sender.send(Job::Warm).unwrap();
            // Quiet noise, which gives no text to type.
            sender.send(Job::Audio(16000, vec![0.0; 16000])).unwrap();
            std::thread::sleep(Duration::from_secs(10));
        }
        drop(sender);
        worker.join().unwrap();
    }
}

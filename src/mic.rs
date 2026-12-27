//! Records while the key is held and hands over each phrase as soon as the speaker pauses.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::core::PCWSTR;
use windows_sys::w;

use crate::speech::Job;
use crate::ui::{self, Overlay};
use crate::{keys, model, settings};

pub enum Key {
    Down,
    Up,
}

const TICK: Duration = Duration::from_millis(50);

// Lengths in frames of 30 ms.
const FRAMES_PER_SECOND: usize = 1000 / 30;
const PAUSE: usize = 700 / 30;
const MIN_PHRASE: usize = 1500 / 30;
// The models get worse and use more memory on longer audio.
const MAX_PHRASE: usize = 18 * FRAMES_PER_SECOND;

/// Quieter than the noise of any microphone that is on, -80 dB.
const MUTED: f32 = 1e-4;

/// Id and short name of every microphone.
pub fn microphones() -> Vec<(String, String)> {
    let devices = cpal::default_host().input_devices().into_iter().flatten();
    devices
        .filter_map(|d| Some((d.id().ok()?.to_string(), short(d.description().ok()?.name()))))
        .collect()
}

/// "Arctis Nova Pro" from "Microphone (3- Arctis Nova Pro)", which Windows makes up.
fn short(name: &str) -> String {
    let Some(name) = name.strip_prefix("Microphone (").and_then(|n| n.strip_suffix(')')) else {
        return name.to_owned();
    };
    match name.split_once("- ") {
        Some((number, rest)) if number.parse::<u32>().is_ok() => rest.to_owned(),
        _ => name.to_owned(),
    }
}

pub fn run(keys: Receiver<Key>, jobs: Sender<Job>) {
    while let Ok(key) = keys.recv() {
        if matches!(key, Key::Up) {
            continue;
        }
        if let Err(problem) = model::chosen() {
            give_up(problem);
            continue;
        }
        // The model loads while the user is already speaking.
        let _ = jobs.send(Job::Warm);
        match Recording::start() {
            Ok(recording) => {
                ui::show(Overlay::Listening);
                let problem = recording.listen(&keys, &jobs);
                ui::show(Overlay::Working);
                if let Some(problem) = problem {
                    give_up(problem);
                }
            }
            Err(err) => give_up(explain(err.kind(), is_blocked())),
        }
        let _ = jobs.send(Job::Finish);
    }
}

fn give_up(problem: &str) {
    // Or the next tap would only end this recording.
    keys::set_talking(false);
    ui::show(Overlay::Message(problem.into()));
}

fn explain(kind: ErrorKind, blocked: bool) -> &'static str {
    match kind {
        _ if blocked => "Windows blocks the microphone. Allow it in Windows Settings, under Privacy.",
        ErrorKind::DeviceNotAvailable => "No microphone found. Is it plugged in?",
        ErrorKind::DeviceBusy => "Another app is keeping the microphone to itself.",
        ErrorKind::HostUnavailable => "Windows sound is not running. Restarting your PC should help.",
        ErrorKind::UnsupportedConfig => "This microphone does not work here. Choose another in Settings.",
        _ => "The microphone does not respond. Plug it in again, or choose another in Settings.",
    }
}

/// Whether the user or an administrator has switched microphones off for apps like this one.
/// Windows does not say so when opening one.
fn is_blocked() -> bool {
    let denies = |root: HKEY, key: PCWSTR| {
        let mut value = [0u16; 16];
        let mut size = size_of_val(&value) as u32;
        let to = value.as_mut_ptr().cast();
        let none = std::ptr::null_mut();
        unsafe { RegGetValueW(root, key, w!("Value"), RRF_RT_REG_SZ, none, to, &mut size) };
        String::from_utf16_lossy(&value).starts_with("Deny")
    };
    let microphone = w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone"
    );
    let desktop_apps = w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone\\NonPackaged"
    );
    denies(HKEY_LOCAL_MACHINE, microphone)
        || denies(HKEY_CURRENT_USER, microphone)
        || denies(HKEY_CURRENT_USER, desktop_apps)
}

struct Recording {
    stream: cpal::Stream,
    samples: Arc<Mutex<Vec<f32>>>,
    /// Why the stream ended by itself.
    broken: Arc<Mutex<Option<ErrorKind>>>,
    rate: i32,
}

impl Recording {
    fn start() -> Result<Self, cpal::Error> {
        let host = cpal::default_host();
        // A chosen microphone that is unplugged gives way to the Windows default.
        let device = settings::get()
            .microphone
            .and_then(|id| host.device_by_id(&id.parse().ok()?))
            .or_else(|| host.default_input_device())
            .ok_or(ErrorKind::DeviceNotAvailable)?;
        let config = device.default_input_config()?;
        let rate = config.sample_rate() as i32;
        let (samples, broken) = (Arc::default(), Arc::default());
        let stream = match config.sample_format() {
            SampleFormat::F32 => open::<f32>(&device, config, &samples, &broken)?,
            SampleFormat::I16 => open::<i16>(&device, config, &samples, &broken)?,
            SampleFormat::I32 => open::<i32>(&device, config, &samples, &broken)?,
            _ => return Err(ErrorKind::UnsupportedConfig.into()),
        };
        stream.play()?;
        Ok(Self { stream, samples, broken, rate })
    }

    /// Records until the key is released. Gives what the user should know if that went wrong.
    fn listen(self, keys: &Receiver<Key>, jobs: &Sender<Job>) -> Option<&'static str> {
        let started = Instant::now();
        let mut loudest = 0f32;
        let mut phrases = Phrases::new(self.rate);
        let send = |audio| {
            let _ = jobs.send(Job::Audio(self.rate, audio));
        };
        loop {
            let released = !matches!(keys.recv_timeout(TICK), Err(RecvTimeoutError::Timeout));
            let broken = *self.broken.lock().unwrap();
            if released && broken.is_none() {
                // People release the key while finishing the last word.
                std::thread::sleep(Duration::from_millis(150));
            }
            let new = std::mem::take(&mut *self.samples.lock().unwrap());
            loudest = new.iter().fold(loudest, |loudest, sample| loudest.max(sample.abs()));
            ui::show(Overlay::Level(loudness(&new)));
            phrases.push(&new).into_iter().for_each(send);
            if released || broken.is_some() {
                break;
            }
        }
        drop(self.stream);
        phrases.finish().into_iter().for_each(send);
        if self.broken.lock().unwrap().is_some() {
            return Some("The microphone stopped. Is it still plugged in?");
        }
        let muted = loudest < MUTED && started.elapsed() > Duration::from_secs(1);
        muted.then(|| {
            if is_blocked() {
                explain(ErrorKind::PermissionDenied, true)
            } else {
                "No sound from the microphone. Is it muted?"
            }
        })
    }
}

fn open<T>(
    device: &cpal::Device,
    config: cpal::SupportedStreamConfig,
    samples: &Arc<Mutex<Vec<f32>>>,
    broken: &Arc<Mutex<Option<ErrorKind>>>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels() as usize;
    let (samples, broken) = (samples.clone(), broken.clone());
    device.build_input_stream(
        config.into(),
        move |data: &[T], _: &_| {
            let mono = data.chunks_exact(channels).map(|frame| {
                frame.iter().map(|&s| <f32 as FromSample<T>>::from_sample_(s)).sum::<f32>()
                    / channels as f32
            });
            samples.lock().unwrap().extend(mono);
        },
        move |err| {
            // The first three do not end the recording.
            let harmless =
                matches!(err.kind(), ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied);
            if !harmless {
                *broken.lock().unwrap() = Some(err.kind());
            }
        },
        None,
    )
}

fn loudness(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

/// Cuts a recording into phrases at the pauses. Audio without any speech is dropped, because
/// the models invent words for it.
pub struct Phrases {
    frame: usize,
    audio: Vec<f32>,
    /// Loudness of every frame since the key went down.
    history: Vec<f32>,
    /// Where `audio` starts in `history`.
    start: usize,
}

impl Phrases {
    pub fn new(rate: i32) -> Self {
        Self {
            frame: rate as usize * 30 / 1000,
            audio: Vec::new(),
            history: Vec::new(),
            start: 0,
        }
    }

    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<f32>> {
        self.audio.extend_from_slice(samples);
        let known = (self.history.len() - self.start) * self.frame;
        self.history.extend(self.audio[known..].chunks_exact(self.frame).map(loudness));

        let mut phrases = Vec::new();
        let quiet = self.quiet();
        while let Some(cut) = split_point(&self.history[self.start..], quiet) {
            let speech = self.has_speech(cut, quiet);
            let phrase = self.audio.drain(..cut * self.frame).collect();
            self.start += cut;
            if speech {
                phrases.push(phrase);
            }
        }
        phrases
    }

    /// What was said since the last pause.
    pub fn finish(self) -> Option<Vec<f32>> {
        let speech = self.has_speech(self.history.len() - self.start, self.quiet());
        speech.then_some(self.audio)
    }

    fn has_speech(&self, frames: usize, quiet: f32) -> bool {
        self.history[self.start..][..frames].iter().any(|&level| level > quiet)
    }

    /// The loudness below which a frame counts as silence, from the last 10 seconds. The gaps
    /// between words show how loud the room is. The limits keep a silent microphone from
    /// making everything speech, and a loud speaker from being taken for the room.
    fn quiet(&self) -> f32 {
        let from = self.history.len().saturating_sub(10 * FRAMES_PER_SECOND);
        let mut recent = self.history[from..].to_vec();
        recent.sort_by(f32::total_cmp);
        let room = recent.get(recent.len() / 10).copied().unwrap_or(0.0);
        (room * 2.5).clamp(0.002, 0.01)
    }
}

/// How many frames to cut off the front, if it is time to cut.
fn split_point(levels: &[f32], quiet: f32) -> Option<usize> {
    let Some(last) = levels.iter().rposition(|&level| level > quiet) else {
        // Only silence so far: keep the last half second, a word may be starting.
        return (levels.len() > FRAMES_PER_SECOND).then(|| levels.len() - FRAMES_PER_SECOND / 2);
    };
    if levels.len() >= MIN_PHRASE && levels.len() - last > PAUSE {
        return Some(last + PAUSE / 2);
    }
    if levels.len() >= MAX_PHRASE {
        // Nobody paused, so cut at the quietest moment of the last 5 seconds.
        let from = MAX_PHRASE - 5 * FRAMES_PER_SECOND;
        return (from..MAX_PHRASE).min_by(|&a, &b| levels[a].total_cmp(&levels[b]));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: i32 = 16000;

    /// Alternating loud and soft, like syllables, over a little room noise.
    fn sound(seconds: f32, volume: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|i| {
                let syllable = if i / 2400 % 2 == 0 { volume } else { volume * 0.1 };
                (i as f32 * 0.2).sin() * syllable + (i as f32 * 1.7).sin() * 0.0005
            })
            .collect()
    }

    /// Phrase lengths in seconds, fed in the way the microphone does it.
    fn phrases(audio: &[f32]) -> Vec<f32> {
        let mut splitter = Phrases::new(RATE);
        let mut found: Vec<_> = audio.chunks(800).flat_map(|c| splitter.push(c)).collect();
        found.extend(splitter.finish());
        found.iter().map(|p| p.len() as f32 / RATE as f32).collect()
    }

    #[test]
    fn splits_at_a_pause_and_keeps_all_speech() {
        let found = phrases(&[sound(3.0, 0.1), sound(1.0, 0.0), sound(2.0, 0.1)].concat());
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0] >= 3.0 && found[1] >= 2.0, "{found:?}");
    }

    #[test]
    fn a_short_breath_does_not_split() {
        assert_eq!(phrases(&[sound(3.0, 0.1), sound(0.4, 0.0), sound(2.0, 0.1)].concat()).len(), 1);
    }

    #[test]
    fn silence_is_never_transcribed() {
        assert!(phrases(&sound(5.0, 0.0)).is_empty());
        assert!(phrases(&[]).is_empty());
    }

    #[test]
    fn microphone_names_lose_what_windows_adds() {
        assert_eq!(short("Microphone (3- Arctis Nova Pro)"), "Arctis Nova Pro");
        assert_eq!(short("Microphone (HD Pro Webcam C920)"), "HD Pro Webcam C920");
        assert_eq!(short("Sonar - Microphone (Virtual)"), "Sonar - Microphone (Virtual)");
    }

    #[test]
    fn a_blocked_microphone_is_named_whatever_windows_reports() {
        assert!(explain(ErrorKind::BackendError, true).contains("Privacy"));
        assert!(explain(ErrorKind::BackendError, false).contains("Plug it in"));
    }

    #[test]
    fn quiet_speech_is_kept() {
        assert_eq!(phrases(&sound(2.0, 0.01)).len(), 1);
    }

    #[test]
    fn nonstop_speech_is_cut_without_losing_audio() {
        let found = phrases(&sound(50.0, 0.1));
        assert!(found.iter().all(|&s| s < 19.0), "{found:?}");
        assert!((found.iter().sum::<f32>() - 50.0).abs() < 0.01, "{found:?}");
    }

    /// Only counts samples, the audio is thrown away.
    #[test]
    #[ignore = "opens the real microphones"]
    fn microphones_deliver_all_audio() {
        for device in cpal::default_host().input_devices().unwrap() {
            let name = device.description().unwrap().name().to_owned();
            let config = device.default_input_config().unwrap();
            let rate = config.sample_rate() as f32;
            let (samples, broken) = (Arc::default(), Arc::default());
            let stream = match config.sample_format() {
                SampleFormat::F32 => open::<f32>(&device, config, &samples, &broken),
                SampleFormat::I16 => open::<i16>(&device, config, &samples, &broken),
                other => panic!("{name}: {other}"),
            };
            let Ok(stream) = stream else {
                println!("{name}: could not open");
                continue;
            };
            let started = Instant::now();
            stream.play().unwrap();
            std::thread::sleep(Duration::from_secs(4));
            let elapsed = started.elapsed().as_secs_f32();
            let got = samples.lock().unwrap().len() as f32 / rate;
            println!("{name}: {got:.3} s of audio in {elapsed:.3} s");
        }
    }
}

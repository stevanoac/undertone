//! Speech models: folders the user picked, with files made for sherpa-onnx.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sherpa_onnx::{
    OfflineMoonshineModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
    OfflineTransducerModelConfig, OfflineWhisperModelConfig,
};

use crate::settings;

const THREADS: i32 = 4;
/// How strongly the user's words are preferred. At 1.5 some names were still misheard.
const HINT_SCORE: f32 = 3.0;
/// A large model on a slow disk needs a while.
const TRY_TIME: Duration = Duration::from_secs(90);

#[derive(Debug, PartialEq)]
enum Kind {
    /// Parakeet and others, with a word list it can listen for the user's words.
    Transducer { joiner: PathBuf, vocab: Option<PathBuf> },
    Moonshine,
    Whisper,
}

#[derive(Debug, PartialEq)]
pub struct Model {
    kind: Kind,
    encoder: PathBuf,
    decoder: PathBuf,
    tokens: PathBuf,
}

impl Model {
    /// None when the folder does not hold a model of a known kind.
    pub fn open(folder: &Path) -> Option<Self> {
        let files: Vec<(String, PathBuf)> = std::fs::read_dir(folder)
            .ok()?
            .flatten()
            .map(|file| (file.file_name().to_string_lossy().to_lowercase(), file.path()))
            .collect();
        let find = |part: &str, endings: &[&str]| {
            files
                .iter()
                .filter(|(name, _)| name.contains(part) && endings.iter().any(|e| name.ends_with(e)))
                // Many come in two sizes, and the small one is as good.
                .min_by_key(|(name, _)| (!name.contains("int8"), name))
                .map(|(_, path)| path.clone())
        };
        let network = |part: &str| find(part, &[".onnx", ".ort"]);
        let (kind, decoder) = if let Some(joiner) = network("joiner") {
            (Kind::Transducer { joiner, vocab: find("bpe", &[".vocab"]) }, network("decoder")?)
        } else if let Some(merged) = network("decoder_model_merged") {
            (Kind::Moonshine, merged)
        } else {
            (Kind::Whisper, network("decoder")?)
        };
        Some(Self { kind, decoder, encoder: network("encoder")?, tokens: find("tokens", &[".txt"])? })
    }

    /// Whether it can listen for the user's words.
    pub fn listens(&self) -> bool {
        matches!(self.kind, Kind::Transducer { vocab: Some(_), .. })
    }

    pub fn load(&self, listen: bool) -> Option<OfflineRecognizer> {
        let path = |path: &Path| Some(path.to_string_lossy().into_owned());
        let (encoder, decoder) = (path(&self.encoder), path(&self.decoder));
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.tokens = path(&self.tokens);
        config.model_config.num_threads = THREADS;
        match &self.kind {
            Kind::Transducer { joiner, vocab } => {
                config.model_config.transducer =
                    OfflineTransducerModelConfig { encoder, decoder, joiner: path(joiner) };
                // Takes about a third longer, so only when there are words to listen for.
                if let Some(vocab) = vocab.as_ref().filter(|_| listen) {
                    config.decoding_method = Some("modified_beam_search".into());
                    config.max_active_paths = 4;
                    config.hotwords_score = HINT_SCORE;
                    config.model_config.modeling_unit = Some("bpe".into());
                    config.model_config.bpe_vocab = path(vocab);
                }
            }
            Kind::Moonshine => {
                config.model_config.moonshine = OfflineMoonshineModelConfig {
                    encoder,
                    merged_decoder: decoder,
                    ..Default::default()
                };
            }
            Kind::Whisper => {
                config.model_config.whisper =
                    OfflineWhisperModelConfig { encoder, decoder, ..Default::default() };
            }
        }
        OfflineRecognizer::create(&config)
    }
}

/// The model from the settings, or what the user should do.
pub fn chosen() -> Result<Model, &'static str> {
    let folder = settings::get().model.ok_or("Choose a speech model in Settings first.")?;
    Model::open(Path::new(&folder)).ok_or("The speech model is gone. Choose one in Settings.")
}

/// The folder itself, or the ones in it.
pub fn find(folder: &Path) -> Vec<PathBuf> {
    if Model::open(folder).is_some() {
        return vec![folder.into()];
    }
    let inside = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut found: Vec<_> =
        inside.map(|entry| entry.path()).filter(|path| Model::open(path).is_some()).collect();
    found.sort();
    found
}

/// What to call it in the list.
pub fn name(folder: &str) -> String {
    let name = Path::new(folder).file_name().unwrap_or_default().to_string_lossy();
    name.trim_start_matches("sherpa-onnx-").trim_start_matches("nemo-").into()
}

/// The same in a word or two, for the overlay: "Parakeet v2".
pub fn label(folder: &str) -> String {
    const TELLING: [&str; 10] =
        ["ultra", "tiny", "base", "small", "medium", "large", "turbo", "en", "tiny.en", "base.en"];
    let name = name(folder);
    let mut parts = name.split('-');
    let first = parts.next().unwrap_or_default();
    let mut label: String = first.chars().take(16).collect();
    if let Some(letter) = label.get_mut(..1) {
        letter.make_ascii_uppercase();
    }
    let version = |part: &&str| {
        let number = part.strip_prefix('v').unwrap_or_default();
        TELLING.contains(part) || !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
    };
    if let Some(part) = parts.find(version) {
        label = format!("{label} {part}");
    }
    label
}

/// Runs the model once in a second copy of the app: the library ends the whole app when it does
/// not like a file.
pub fn try_out(folder: &Path) -> Result<(), &'static str> {
    const BROKEN: &str = "That model does not work here.";
    // The test program does not know what to do with these arguments.
    #[cfg(test)]
    let app = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/release/undertone.exe"));
    #[cfg(not(test))]
    let app = std::env::current_exe().map_err(|_| BROKEN)?;
    let mut child = Command::new(app)
        .arg("--check")
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| BROKEN)?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(None) if started.elapsed() < TRY_TIME => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("That model took too long to load.");
            }
            _ => return Err(BROKEN),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder_with(name: &str, files: &[&str]) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("undertone-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        for file in files {
            std::fs::write(folder.join(file), "").unwrap();
        }
        folder
    }

    #[test]
    fn each_kind_is_told_by_its_files() {
        let folder = folder_with("parakeet", &[
            "encoder.int8.onnx", "encoder.int8.weights", "decoder.int8.onnx", "joiner.int8.onnx",
            "tokens.txt", "bpe.vocab",
        ]);
        let model = Model::open(&folder).unwrap();
        assert!(model.listens());
        assert_eq!(model.encoder, folder.join("encoder.int8.onnx"));
        std::fs::remove_file(folder.join("tokens.txt")).unwrap();
        assert_eq!(Model::open(&folder), None, "incomplete");
        std::fs::remove_dir_all(folder).unwrap();

        let folder = folder_with("moonshine", &[
            "encoder_model.ort", "decoder_model_merged.ort", "tokens.txt",
        ]);
        let model = Model::open(&folder).unwrap();
        assert!(model.kind == Kind::Moonshine && !model.listens());
        std::fs::remove_dir_all(folder).unwrap();

        let folder = folder_with("whisper", &[
            "tiny-encoder.onnx", "tiny-encoder.int8.onnx", "tiny-decoder.onnx",
            "tiny-decoder.int8.onnx", "tiny-tokens.txt",
        ]);
        let model = Model::open(&folder).unwrap();
        assert_eq!(model.kind, Kind::Whisper);
        assert_eq!(model.decoder, folder.join("tiny-decoder.int8.onnx"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn labels_are_short() {
        for (folder, short) in [
            ("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8", "Parakeet v2"),
            ("sherpa-onnx-nemo-parakeet-tdt-0.6b-ultra-int8", "Parakeet ultra"),
            ("sherpa-onnx-moonshine-base-en-quantized-2026-02-27", "Moonshine base"),
            ("sherpa-onnx-whisper-tiny.en", "Whisper tiny.en"),
            ("español", "Español"),
            ("ñandú", "ñandú"),
            ("", ""),
        ] {
            assert_eq!(label(&format!("C:\\models\\{folder}")), if folder.is_empty() { "Models" } else { short });
        }
    }

    #[test]
    fn models_are_found_one_folder_down() {
        let folder = folder_with("several", &["readme.txt"]);
        assert!(find(&folder).is_empty());
        for name in ["b", "a", "empty"] {
            std::fs::create_dir(folder.join(name)).unwrap();
        }
        for file in ["a/x-encoder.onnx", "a/x-decoder.onnx", "a/x-tokens.txt"] {
            std::fs::write(folder.join(file), "").unwrap();
            std::fs::write(folder.join(file.replace("a/", "b/")), "").unwrap();
        }
        assert_eq!(find(&folder), [folder.join("a"), folder.join("b")]);
        assert_eq!(find(&folder.join("a")), [folder.join("a")]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Needs `cargo build --release` first.
    #[test]
    #[ignore = "loads the real models"]
    fn a_broken_model_is_refused_and_does_no_harm() {
        let folder = folder_with("broken", &["encoder.onnx", "decoder.onnx", "tokens.txt"]);
        assert!(try_out(&folder).is_err());
        std::fs::remove_dir_all(folder).unwrap();
        let models = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/models"));
        for folder in find(models) {
            assert_eq!(try_out(&folder), Ok(()), "{folder:?}");
        }
    }
}

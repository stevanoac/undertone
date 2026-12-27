# Undertone

Hold a key, speak, and your words appear at the cursor in almost any Windows app. The speech model runs on your own PC.

![Undertone listening in Notepad, then writing the sentence](docs/demo.gif)

- **Light:** lives in the tray, runs on the processor and leaves your graphics card alone. The model leaves memory when you haven't used it for a while.
- **Your words:** teach it names and terms it gets wrong.
- **History:** find, copy and correct what you dictated.
- **Never presses Enter:** you decide when a message is sent.

## Install

You need 64-bit Windows 10 (version 1809 or later) or Windows 11.

1. Download `Undertone-Setup` from the [latest release](https://github.com/stevanoac/undertone/releases/latest) and run it. It needs no administrator rights.
2. Windows may warn about an unknown publisher, because the installer isn't signed. Choose **More info**, then **Run anyway**.
3. Download a speech model, see below. Undertone doesn't come with one.
4. Choose the model's folder when Undertone asks for it.

Then hold **right Ctrl**, speak, and let go. Right-click the microphone in the hidden icons of the taskbar for the settings.

<img src="docs/settings.png" width="460" alt="The settings: key, microphone, speech model, overlay, memory and start with Windows">

## Speech models

Undertone uses Parakeet, Moonshine and Whisper models made for [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx). These have been tested:

| Model | Languages | Download | Notes |
| --- | --- | --- | --- |
| [Parakeet v2](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2) | English | 460 MB | Most accurate in English |
| [Parakeet ultra](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-ultra-int8.tar.bz2) | English, Spanish | 465 MB | Best choice for both |
| [Moonshine base](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-moonshine-base-en-quantized-2026-02-27.tar.bz2) | English | 106 MB | Fastest, with less than half the memory |
| [Whisper tiny](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-whisper-tiny.tar.bz2) | English, Spanish | 111 MB | Makes more mistakes |

Unpack the download in File Explorer, or with this command in the folder where you want to keep it:

```powershell
tar -xf "$HOME\Downloads\sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2"
```

Keep the folder where it is: Undertone uses the model from there. Each model has its own licence, which its makers publish with it.

## Privacy

Undertone has no network code. Your voice is turned into text on your PC and is never saved.

What you dictate is kept as plain text in `%APPDATA%\undertone\history.json`, so you can find it again. You can delete it or turn it off under **History**.

Undertone pastes the text with Ctrl+V and then puts back what you had copied. It keeps dictated text out of the Windows clipboard history.

## Known limits

- **Overlay at the cursor:** this only works in apps that share where their cursor is. In others, such as Discord, the overlay appears at the bottom of the screen.
- **Languages:** only English and Spanish have been tested. Text in Greek or Cyrillic letters is not typed, because the models sometimes mistake English or Spanish for another language.
- **Your words:** only some models, such as Parakeet, can listen for them. With others, Undertone replaces what was misheard.
- **Apps run as administrator:** Windows doesn't let Undertone type in them.

## Build it yourself

You need [Rust](https://rustup.rs) with the Visual Studio C++ build tools. The first build downloads the speech engine.

```powershell
cargo run --release
```

`installer\release.ps1` builds the installer and needs [Inno Setup 6](https://jrsoftware.org/isinfo.php).

`cargo test --release` runs the quick tests. The others use real models, Notepad or the settings window, and are marked `ignore` in the code with the reason.

## Licence

[MIT](LICENSE). The licences of the speech engine and other components are in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).

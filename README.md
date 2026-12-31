# Dictate

A lightweight, native Windows hold-to-talk dictation utility written in Rust with Win32. Inspired by Claude's Quick Write, Dictate puts your spoken words where your cursor is and stays out of the way the rest of the time.

Transcription is powered by Google's Gemini `gemini-transcribe-live-1` API, and the free tier is supported.

## Features

- **Hold-to-talk and hands-free dictation.** Hold `Right Ctrl` or `Right Alt` to talk. Double-tap `Right Alt` to start hands-free dictation, then tap it again to stop; hands-free mode also stops if no speech is heard within 10 seconds of starting.
- **Floating pill HUD.** A compact, Claude Quick Write-style overlay with automatic Windows dark/light theme detection, high-contrast and reduced-motion support, spring-based entrance and resize animations with a smooth shrink-and-fade exit, an outward-rippling 5-bar voice meter, per-word blur-sharpen reveal, and a perimeter glow with shimmer while cleaning up. Click-to-stop support lets you cancel cleanup by clicking the pill or its square stop button.
- **Smart cleanup or verbatim mode.** Optionally remove filler words such as "um" and apply mid-sentence corrections. Turn cleanup off to insert exactly what was said.
- **Custom vocabulary.** Add words and names to `words.txt` (up to 30 entries) so transcription recognizes them correctly.
- **Safe clipboard fallback.** If no writable text box is focused, if the active field is a password box, or if you switch windows while dictating, the text goes to the clipboard instead of being typed.
- **Minimal background footprint.** A tiny resident key-listener waits for your shortcut and spawns a short-lived worker for each dictation. The worker exits as soon as the text is inserted.

## Requirements

- Windows 10 or Windows 11 (x64)
- Rust toolchain with `cargo` on your `PATH`
- A free Gemini API key from <https://aistudio.google.com/apikey>

## Setup and Installation

1. Clone the repository:

   ```powershell
   git clone https://github.com/CouchCat/Dictate-Speach-To-Text.git
   cd Dictate-Speach-To-Text
   ```

2. Store your Gemini API key securely in Windows Credential Manager. The key is never written to a file:

   ```powershell
   cmdkey /generic:Dictate /user:gemini /pass:YOUR_API_KEY
   ```

3. Build and launch the app:

   ```powershell
   powershell -ExecutionPolicy Bypass -File .\build.ps1
   ```

   This builds the release binary, embeds `dictate.ico`, restarts any running instance, and launches `Dictate.exe`.

   Alternatively, run `cargo build --release` and launch `target\release\dictate.exe` yourself.

## How to Use

- **Hold to talk:** Hold `Right Ctrl`, speak, then release to insert the text. `Right Alt` works the same way.
- **Hands-free:** Double-tap `Right Alt` to start, then tap `Right Alt` once to stop. In hands-free mode, other keys do not cancel dictation.
- **Cancel or skip cleanup:** Press `Esc` to cancel dictation. During cleanup, `Esc` inserts the raw words as you said them. Clicking the pill or the square stop button during cleanup also stops cleanup and inserts the raw words.
- **Short press protection:** A press shorter than 0.7 seconds sends nothing.
- **Session limit:** Dictation stops automatically after 2 minutes.
- **Shortcuts stay usable:** Pressing another key while holding cancels dictation, so shortcuts such as `Right Ctrl + C` continue to work normally.
- **Clipboard fallback:** When typing is not safe, the text is placed on the clipboard instead.

## Tray Menu Options

- **Clean up dictation** - Toggle smart cleanup (remove fillers and apply mid-sentence corrections) versus verbatim transcription.
- **Right Alt too** - Enable or disable `Right Alt` as a dictation key.
- **Words to recognize...** - Edit `words.txt` for custom vocabulary. One word or name per line; the first 30 entries are used.
- **Start with Windows** - Launch Dictate automatically when you sign in.
- **Quit** - Exit Dictate.

## Privacy and Security

- Your API key is stored in Windows Credential Manager under the name `Dictate`. It is never saved in project files or configuration.
- Audio is streamed to Google Gemini only while you are actively dictating. Note that on the free plan, Google may use your data to improve its products.
- Password fields are skipped. If Dictate detects a password box, it puts the transcription on the clipboard instead of typing it.
- Dictate stores no personal data or logs.

## Project Layout and Development

| File | Purpose |
| --- | --- |
| `src/main.rs` | Entry point and mode dispatch |
| `src/resident.rs` | Resident key listener, single-instance handling, and tray icon |
| `src/menu.rs` | Tray menu window, rendering and animations |
| `src/talk.rs` | One dictation session from start to finish |
| `src/bar.rs` | Floating pill HUD rendering and animations |
| `src/mic.rs` | Microphone capture |
| `src/net.rs` | Gemini live transcription connection and message handling |
| `src/put.rs` | Text insertion and clipboard fallback |
| `src/settings.rs` | API key lookup, preferences, and vocabulary helpers |
| `build.ps1` | Release build, icon embedding, restart, and launch script |
| `dictate.ico` | Application and tray icon |
| `Cargo.toml` | Rust package manifest |
| `Cargo.lock` | Locked dependency versions (keep this file) |

Run the test suite with:

```powershell
cargo test
```

For manual testing, debug builds read a 16 kHz mono WAV file instead of the microphone. Set `DICTATE_WAV` to the WAV file path:

```powershell
$env:DICTATE_WAV = "C:\path\to\sample.wav"
```

Debug builds can also save a picture of every HUD and tray menu state into a folder:

```powershell
cargo run -- --shots FOLDER
```

## Uninstall

1. Open the tray menu and turn off **Start with Windows**.
2. Choose **Quit** from the tray menu.
3. Remove the stored key from Windows Credential Manager:

   ```powershell
   cmdkey /delete:Dictate
   ```

4. Delete the application folder.
5. Optionally revoke your API key at <https://aistudio.google.com/apikey>.

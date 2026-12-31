//! Hold Right Ctrl, talk, let go: the words land where the cursor is. Right Alt works too, and tapped twice it stays on until the next tap.
//! `Dictate.exe` only waits for the key. It starts `Dictate.exe --talk` for each dictation,
//! which owns the mic, the network and the bar, and is gone when the words are in.
#![windows_subsystem = "windows"]

mod bar;
mod menu;
mod mic;
mod net;
mod put;
mod resident;
mod settings;
mod talk;

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RCONTROL, VK_RMENU};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--talk") => talk::run(VK_RCONTROL),
        Some("--talk-alt") => talk::run(VK_RMENU),
        // For checking the look: debug builds write one .bmp per state into the given folder.
        #[cfg(debug_assertions)]
        Some("--shots") => bar::shots(args.get(1).expect("--shots needs a folder")),
        _ => resident::run(),
    }
}

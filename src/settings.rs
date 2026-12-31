//! Two small files next to the exe: Dictate.ini (clean up on or off) and words.txt (words to recognize).
use std::path::PathBuf;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Security::Credentials::{CredFree, CredReadW, CRED_TYPE_GENERIC};
use windows::Win32::System::WindowsProgramming::{GetPrivateProfileIntW, WritePrivateProfileStringW};

fn beside(name: &str) -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name(name)
}
pub fn words_file() -> PathBuf {
    beside("words.txt")
}
/// One word or name per line. Quick write sends 30 at most, so does this.
pub fn words() -> Vec<String> {
    let all = std::fs::read_to_string(words_file()).unwrap_or_default();
    all.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|w| !w.is_empty()).take(30).map(String::from).collect()
}
fn read_flag(name: PCWSTR) -> bool {
    unsafe { GetPrivateProfileIntW(w!("dictate"), name, 1, &HSTRING::from(beside("Dictate.ini").as_os_str())) != 0 }
}
fn write_flag(name: PCWSTR, on: bool) {
    let value = if on { w!("1") } else { w!("0") };
    let _ = unsafe { WritePrivateProfileStringW(w!("dictate"), name, value, &HSTRING::from(beside("Dictate.ini").as_os_str())) };
}
/// "Clean up dictation", on unless turned off.
pub fn cleanup() -> bool {
    read_flag(w!("cleanup"))
}
pub fn set_cleanup(on: bool) {
    write_flag(w!("cleanup"), on)
}
/// "Right Alt too", on unless turned off.
pub fn right_alt() -> bool {
    read_flag(w!("right_alt"))
}
pub fn set_right_alt(on: bool) {
    write_flag(w!("right_alt"), on)
}
/// The Gemini key, kept by Windows Credential Manager under the name "Dictate".
pub fn key() -> Option<String> {
    unsafe {
        let mut found = std::ptr::null_mut();
        CredReadW(w!("Dictate"), CRED_TYPE_GENERIC, None, &mut found).ok()?;
        let secret = std::slice::from_raw_parts((*found).CredentialBlob, (*found).CredentialBlobSize as usize);
        // cmdkey and the Credential Manager window both store UTF-16.
        let wide: Vec<u16> = secret.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        CredFree(found.cast());
        Some(String::from_utf16_lossy(&wide).trim().to_string()).filter(|k| !k.is_empty())
    }
}

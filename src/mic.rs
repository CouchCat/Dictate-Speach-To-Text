//! Microphone capture as 16 kHz mono 16-bit chunks.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use windows::core::{Owned, Result as WinResult, PCWSTR};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, E_ACCESSDENIED, HANDLE};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, AudioCategory_Speech, AudioClientProperties, IAudioCaptureClient,
    IAudioClient2, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const SAMPLE_RATE: u32 = 16_000;
/// 50 ms per chunk.
const BUFFER_SAMPLES: usize = 800;
/// How much sound Windows keeps if this thread is late, in 100 ns steps: 1 second.
const KEEP: i64 = 10_000_000;

pub struct Mic {
    stop: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    thread: Option<JoinHandle<()>>,
}

impl Mic {
    /// Opens the default microphone and starts at once. Sends chunks of 16 kHz mono 16-bit samples.
    pub fn start(out: Sender<Vec<i16>>) -> Result<Mic, &'static str> {
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0f32.to_bits()));
        let (ready, started) = channel();
        let (stop2, level2) = (stop.clone(), level.clone());
        let thread = thread::Builder::new()
            .name("mic".into())
            .spawn(move || unsafe {
                match Capture::open() {
                    Ok(capture) => {
                        let _ = ready.send(Ok(()));
                        capture.pump(&stop2, &level2, &out);
                    }
                    Err(e) => {
                        let _ = ready.send(Err(open_error(&e)));
                    }
                }
            })
            .map_err(|_| "The microphone did not start")?;
        started.recv().unwrap_or(Err("The microphone did not start"))?;
        Ok(Mic { stop, level, thread: Some(thread) })
    }

    /// How loud it is right now, 0.0 to 1.0.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

impl Drop for Mic {
    /// Hands over the last bit of sound and turns the mic off before returning.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Capture {
    client: IAudioClient2,
    sound: IAudioCaptureClient,
    event: Owned<HANDLE>,
}

impl Capture {
    unsafe fn open() -> WinResult<Capture> {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let client: IAudioClient2 =
            devices.GetDefaultAudioEndpoint(eCapture, eConsole)?.Activate(CLSCTX_ALL, None)?;
        // Without this the laptop's noise filter takes the voice for noise and turns it into silence.
        client.SetClientProperties(&AudioClientProperties {
            cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
            eCategory: AudioCategory_Speech,
            ..Default::default()
        })?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, KEEP, 0, &format, None)?;
        let event = Owned::new(CreateEventW(None, false, false, PCWSTR::null())?);
        client.SetEventHandle(*event)?;
        let sound = client.GetService()?;
        client.Start()?;
        Ok(Capture { client, sound, event })
    }

    unsafe fn pump(&self, stop: &AtomicBool, level: &AtomicU32, out: &Sender<Vec<i16>>) {
        let mut chunk = Vec::with_capacity(BUFFER_SAMPLES);
        loop {
            // Read before the last round, so sound from before the key went up is not lost.
            let last = stop.load(Ordering::Acquire);
            let alive = self.read(&mut chunk).is_ok();
            while chunk.len() >= BUFFER_SAMPLES {
                let rest = chunk.split_off(BUFFER_SAMPLES);
                store_level(level, &chunk);
                let _ = out.send(std::mem::replace(&mut chunk, rest));
            }
            if last || !alive {
                break;
            }
            WaitForSingleObject(*self.event, 50);
        }
        if !chunk.is_empty() {
            let _ = out.send(chunk);
        }
        let _ = self.client.Stop();
    }

    /// Everything Windows has ready. An error means the mic is gone, such as unplugged.
    unsafe fn read(&self, chunk: &mut Vec<i16>) -> WinResult<()> {
        while self.sound.GetNextPacketSize()? > 0 {
            let (mut data, mut count, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            self.sound.GetBuffer(&mut data, &mut count, &mut flags, None, None)?;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                chunk.resize(chunk.len() + count as usize, 0);
            } else {
                chunk.extend_from_slice(std::slice::from_raw_parts(data.cast::<i16>(), count as usize));
            }
            self.sound.ReleaseBuffer(count)?;
        }
        Ok(())
    }
}

fn open_error(e: &windows::core::Error) -> &'static str {
    if e.code() == ERROR_NOT_FOUND.to_hresult() {
        "No microphone found"
    } else if e.code() == E_ACCESSDENIED {
        "Windows blocks the microphone"
    } else {
        "The microphone did not start"
    }
}

fn store_level(level: &AtomicU32, samples: &[i16]) {
    let l = level_from_samples(samples);
    level.store(l.to_bits(), Ordering::Relaxed);
}

/// 0 is a quiet room, 1 is loud.
pub fn level_from_samples(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum / samples.len() as f64).sqrt() as f32;
    level_from_rms(rms)
}

fn level_from_rms(rms: f32) -> f32 {
    if !(rms > 0.0) {
        return 0.0;
    }
    let db = 20.0 * (rms / 32768.0).log10();
    ((db + 50.0) / 35.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(amplitude: f32, freq: f32) -> Vec<i16> {
        (0..BUFFER_SAMPLES)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                (amplitude * (2.0 * std::f32::consts::PI * freq * t).sin()) as i16
            })
            .collect()
    }

    #[test]
    fn silence_gives_zero() {
        assert_eq!(level_from_samples(&[0i16; BUFFER_SAMPLES]), 0.0);
    }

    #[test]
    fn loud_sine_gives_near_one() {
        let level = level_from_samples(&sine(32767.0, 1000.0));
        assert!(level > 0.99 && level <= 1.0, "level {level}");
    }

    #[test]
    fn quiet_room_gives_zero() {
        let noise: Vec<i16> = (0..BUFFER_SAMPLES).map(|i| ((i % 9) as i16) - 4).collect();
        assert_eq!(level_from_samples(&noise), 0.0);
    }

    #[test]
    fn normal_speech_is_between_half_and_one() {
        let level = level_from_samples(&sine(3000.0, 440.0));
        assert!(level >= 0.5 && level <= 1.0, "level {level}");
    }

    #[test]
    fn bad_rms_is_zero() {
        assert_eq!(level_from_rms(-1.0), 0.0);
        assert_eq!(level_from_rms(f32::NAN), 0.0);
        assert_eq!(level_from_rms(0.0), 0.0);
    }

    /// Opens the real microphone for a second. Nothing is kept. Run by hand.
    #[test]
    #[ignore]
    fn real_microphone() {
        let (out, heard) = std::sync::mpsc::channel();
        let mic = Mic::start(out).expect("mic");
        std::thread::sleep(std::time::Duration::from_secs(1));
        let level = mic.level();
        drop(mic);
        let sound: Vec<i16> = heard.iter().flatten().collect();
        let peak = sound.iter().map(|s| s.unsigned_abs()).max();
        println!("{} samples, level {level:.2}, peak {peak:?} (0 means muted or blocked)", sound.len());
        assert!(sound.len() > 12_000);
    }
}

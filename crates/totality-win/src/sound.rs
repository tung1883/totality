//! The small sound played when the search window opens. It is made here (a short soft blip, no file to ship) and
//! played through the Windows sound API, so it needs no audio library and does not block.
//!
//! The audio device is kept open between plays (opening it takes long enough to be heard as a delay after the key press).
//! To keep that harmless: it is closed after a long time without a play, opened again after the PC wakes from sleep, and
//! opened again whenever it stops accepting sound (headphones unplugged, default device changed).
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use windows_sys::Win32::Media::Audio::{waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_MAPPER};

const RATE: u32 = 44_100;
/// Seconds without a play after which the audio device is closed.
const IDLE_SECS: u64 = 10 * 60;

/// 0 to 100; 50 is the level the blip was made at, 100 is twice as loud.
static VOLUME: AtomicU32 = AtomicU32::new(50);
/// Is the sound wanted (the device is opened again after a wake from sleep only then)?
static WANTED: AtomicBool = AtomicBool::new(false);
static LAST_USE: AtomicU64 = AtomicU64::new(0);
static WAV: OnceLock<Vec<u8>> = OnceLock::new();

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A 16-bit mono WAV of about 110 ms: a soft rising two-tone blip that fades out quickly.
fn blip() -> Vec<u8> {
    let n = (RATE as f32 * 0.11) as usize;
    let mut pcm: Vec<u8> = Vec::with_capacity(n * 2);
    let mut phase = 0.0f32;
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let freq = 640.0 + 760.0 * (t / 0.11).min(1.0); // rises from 640 to 1400 Hz
        phase += 2.0 * std::f32::consts::PI * freq / RATE as f32;
        let attack = (t / 0.004).min(1.0); // no click at the start
        let decay = (-t * 30.0).exp(); // and a quick fade
        let s = (phase.sin() * 0.7 + (phase * 2.0).sin() * 0.15) * attack * decay * 0.32;
        pcm.extend_from_slice(&((s * i16::MAX as f32) as i16).to_le_bytes());
    }
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // size of the format block
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes()); // bytes per second
    wav.extend_from_slice(&2u16.to_le_bytes()); // bytes per sample frame
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    wav
}

/// The samples of the blip at a volume (0 to 100; 50 is as made).
fn scaled(pcm: &[u8], volume: u32) -> Vec<u8> {
    let gain = volume.min(100) as f32 / 50.0;
    pcm.chunks_exact(2).flat_map(|c| (((i16::from_le_bytes([c[0], c[1]]) as f32) * gain).clamp(-32768.0, 32767.0) as i16).to_le_bytes()).collect()
}

/// The audio device with the sound loaded in it, ready to play.
struct Player {
    out: HWAVEOUT,
    hdr: Box<WAVEHDR>,
    _pcm: Vec<u8>, // the buffer the header points into
    volume: u32,   // what it was loaded at
}

// the handle is only used while the lock below is held
unsafe impl Send for Player {}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            waveOutReset(self.out);
            waveOutUnprepareHeader(self.out, &mut *self.hdr, std::mem::size_of::<WAVEHDR>() as u32);
            waveOutClose(self.out);
        }
    }
}

static PLAYER: Mutex<Option<Player>> = Mutex::new(None);

fn open_player() -> Option<Player> {
    let volume = VOLUME.load(Ordering::Relaxed);
    let mut pcm = scaled(&WAV.get_or_init(blip)[44..], volume);
    let fmt = WAVEFORMATEX { wFormatTag: 1, nChannels: 1, nSamplesPerSec: RATE, nAvgBytesPerSec: RATE * 2, nBlockAlign: 2, wBitsPerSample: 16, cbSize: 0 };
    unsafe {
        let mut out: HWAVEOUT = std::ptr::null_mut();
        if waveOutOpen(&mut out, WAVE_MAPPER, &fmt, 0, 0, 0) != 0 || out.is_null() {
            return None;
        }
        let mut hdr: Box<WAVEHDR> = Box::new(std::mem::zeroed());
        hdr.lpData = pcm.as_mut_ptr();
        hdr.dwBufferLength = pcm.len() as u32;
        if waveOutPrepareHeader(out, &mut *hdr, std::mem::size_of::<WAVEHDR>() as u32) != 0 {
            waveOutClose(out);
            return None;
        }
        Some(Player { out, hdr, _pcm: pcm, volume })
    }
}

/// Wake from sleep: the open device is probably dead, so let go of it; open it again a little later (the audio service
/// needs a moment after a wake) if the sound is wanted.
unsafe extern "system" fn on_power(_context: *const std::ffi::c_void, kind: u32, _setting: *const std::ffi::c_void) -> u32 {
    const PBT_APMRESUMESUSPEND: u32 = 0x7;
    const PBT_APMRESUMEAUTOMATIC: u32 = 0x12;
    if kind == PBT_APMRESUMESUSPEND || kind == PBT_APMRESUMEAUTOMATIC {
        if let Ok(mut g) = PLAYER.lock() {
            *g = None;
        }
        if WANTED.load(Ordering::Relaxed) {
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(3));
                warm_up();
            });
        }
    }
    0
}

/// Once: the idle check, and the wish to hear about a wake from sleep.
fn start_watchers() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            if now_secs().saturating_sub(LAST_USE.load(Ordering::Relaxed)) > IDLE_SECS {
                if let Ok(mut g) = PLAYER.try_lock() {
                    *g = None; // not used for a long time: give the audio device back
                }
            }
        });
        use windows_sys::Win32::System::Power::{PowerRegisterSuspendResumeNotification, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS};
        // kept for the whole run: the system calls it from its own thread
        static PARAMS: OnceLock<usize> = OnceLock::new();
        let params = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(on_power), Context: std::ptr::null_mut() }));
        PARAMS.get_or_init(|| params as *mut _ as usize);
        let mut handle = std::ptr::null_mut();
        unsafe {
            PowerRegisterSuspendResumeNotification(2 /* DEVICE_NOTIFY_CALLBACK */, params as *mut _ as *mut std::ffi::c_void, &mut handle);
        }
    });
}

/// Set the volume, 0 to 100 (50 is the level the sound was made at). A change shows from the next play.
pub fn set_volume(percent: u32) {
    VOLUME.store(percent.min(100), Ordering::Relaxed);
}

/// Open the audio device ahead of the first play (call it at startup, off the main thread).
pub fn warm_up() {
    WANTED.store(true, Ordering::Relaxed);
    LAST_USE.store(now_secs(), Ordering::Relaxed);
    start_watchers();
    let mut p = PLAYER.lock().unwrap();
    if p.is_none() {
        *p = open_player();
    }
}

/// Play the opening sound without waiting for it to end. The device is normally already open, so it starts at once;
/// if it is gone it is opened again, and failing that the plain Windows call plays it.
pub fn play_open() {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    if VOLUME.load(Ordering::Relaxed) == 0 {
        return;
    }
    WANTED.store(true, Ordering::Relaxed);
    LAST_USE.store(now_secs(), Ordering::Relaxed);
    start_watchers();
    let mut guard = PLAYER.lock().unwrap();
    if guard.as_ref().is_some_and(|p| p.volume != VOLUME.load(Ordering::Relaxed)) {
        *guard = None; // the volume changed: load the sound again at the new level
    }
    for attempt in 0..2 {
        if guard.is_none() {
            *guard = open_player();
        }
        let Some(p) = guard.as_mut() else { break };
        unsafe {
            waveOutReset(p.out); // stops a sound still playing, and gives the buffer back
            if waveOutWrite(p.out, &mut *p.hdr, std::mem::size_of::<WAVEHDR>() as u32) == 0 {
                return;
            }
        }
        if attempt == 0 {
            *guard = None; // the device went away: open it again once
        }
    }
    let wav = scaled(&WAV.get_or_init(blip)[44..], VOLUME.load(Ordering::Relaxed));
    let mut full = WAV.get_or_init(blip)[..44].to_vec();
    full.extend_from_slice(&wav);
    // the plain call reads the memory while it plays, so it must outlive this function
    let full: &'static [u8] = Box::leak(full.into_boxed_slice());
    unsafe {
        PlaySoundW(full.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sound_is_a_valid_short_wav() {
        let w = blip();
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        let data = u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize;
        assert_eq!(w.len(), 44 + data);
        assert!(data > 8_000 && data < 12_000, "about 110 ms of 16-bit mono at 44.1 kHz");
        assert!(w[44..].chunks(2).any(|s| i16::from_le_bytes([s[0], s[1]]).abs() > 2000), "it is not silent");
    }

    #[test]
    fn volume_scales_the_samples() {
        let w = blip();
        let peak = |v: &[u8]| v.chunks(2).map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs()).max().unwrap();
        let (p50, p100, p0, p25) = (peak(&scaled(&w[44..], 50)), peak(&scaled(&w[44..], 100)), peak(&scaled(&w[44..], 0)), peak(&scaled(&w[44..], 25)));
        assert_eq!(p50, peak(&w[44..]), "50 is the level it was made at");
        assert!((p100 as i32 - 2 * p50 as i32).abs() <= 2, "100 is twice as loud");
        assert!((p25 as i32 - p50 as i32 / 2).abs() <= 2, "25 is half");
        assert_eq!(p0, 0, "0 is silent");
    }
}

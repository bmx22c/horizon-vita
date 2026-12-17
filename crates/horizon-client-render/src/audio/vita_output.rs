//! The PS Vita's sound output: a 48 kHz stereo sceAudioOut port
//! (`horizon_threads::vita_audio::Port`), fed by a thread that mixes [`GRAIN`] frames at a time
//! (`mix`) and hands them to the port, which blocks until the hardware has finished the buffer
//! before last (about 21 ms each; the port alternates two, see `Port`).

use super::{Mixer, Result, mix};
use horizon_threads::vita_audio::Port;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Frames per output call: a multiple of 64, as the port requires.
const GRAIN: usize = 1024;
const RATE: u32 = 48_000;
const CHANNELS: usize = 2;

/// The thread feeding the port; dropping it stops the thread, which closes the port.
pub struct Output {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Output {
    pub fn open(mixer: Arc<Mutex<Mixer>>) -> Result<Self> {
        let mut port = Port::open(GRAIN, RATE)
            .map_err(|code| format!("sceAudioOutOpenPort failed: {code:#x}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::Builder::new()
            .name("horizon-audio".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                // A late buffer is heard as a click: this thread runs ahead of every other.
                horizon_threads::audio_current();
                let mut mixed = vec![0.0f32; GRAIN * CHANNELS];
                let mut samples = vec![0i16; GRAIN * CHANNELS];
                let mut late = Late::default();
                while !stopping.load(Ordering::Relaxed) {
                    late.check();
                    match mixer.lock() {
                        Ok(mut m) => mix(&mut m, &mut mixed, CHANNELS, RATE),
                        Err(_) => mixed.fill(0.0),
                    }
                    for (out, s) in samples.iter_mut().zip(&mixed) {
                        *out = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                    late.mixed();
                    port.output(&samples);
                }
            })?;
        log::info!("Horizon: audio output sceAudioOut ({RATE} Hz, {CHANNELS} channels, i16)");
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

/// Buffers mixed too late, so the console ran out of sound (a click), and music pieces its decoder
/// hadn't finished in time (`STREAM_LATE`, a moment of silence): counted and logged every 10 s
/// while there are any, to show what a crackle was.
#[derive(Default)]
struct Late {
    /// When the port took the last buffer, so the one playing ends a grain later.
    taken: Option<std::time::Instant>,
    buffers: u32,
    worst: std::time::Duration,
    logged: Option<std::time::Instant>,
}

impl Late {
    /// The port has just taken a buffer: the next must be ready within a grain.
    fn check(&mut self) {
        let now = std::time::Instant::now();
        self.taken = Some(now);
        let due = self
            .logged
            .is_none_or(|at| now - at >= std::time::Duration::from_secs(10));
        let music = super::STREAM_LATE.load(Ordering::Relaxed);
        if due && (self.buffers > 0 || music > 0) {
            super::STREAM_LATE.fetch_sub(music, Ordering::Relaxed);
            log::warn!(
                "Horizon: sound ran late: {} buffers (worst {} ms over a {} ms buffer), {music} music pieces",
                self.buffers,
                self.worst.as_millis(),
                GRAIN as u64 * 1000 / u64::from(RATE)
            );
            self.buffers = 0;
            self.worst = std::time::Duration::ZERO;
            self.logged = Some(now);
        }
    }

    /// The next buffer is mixed: late if the one playing had already ended.
    fn mixed(&mut self) {
        let Some(taken) = self.taken else { return };
        let took = taken.elapsed();
        let grain = std::time::Duration::from_micros(GRAIN as u64 * 1_000_000 / u64::from(RATE));
        if took > grain {
            self.buffers += 1;
            self.worst = self.worst.max(took);
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

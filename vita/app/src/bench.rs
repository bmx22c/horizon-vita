//! A CPU probe built on Horizon's terrain noise (`horizon_core::noise`), the same double-precision
//! code world generation runs. One "chunk grid" is the 5 x 49 x 5 corner points vanilla's
//! overworld samples per chunk (cells of 4 x 8 x 4 over 16 x 384 x 16), each read from a 9-octave
//! normal noise like continentalness. It measures the noise share of terrain shaping only, not a
//! whole chunk's generation (surface rules, features, carvers and lighting come on top).

use horizon_core::noise::{Noise, NoiseStack, NormalNoise};
use horizon_core::random::XoroshiroRandom;
use std::hint::black_box;
use std::time::{Duration, Instant};

/// Corner points of one chunk's noise grid in vanilla's overworld.
pub const CHUNK_POINTS: u64 = 5 * 49 * 5;
/// How long each phase (one core, then all cores) runs.
pub const RUN_TIME: Duration = Duration::from_secs(2);

/// What one worker measured.
#[derive(Clone, Copy, Debug)]
pub struct CoreResult {
    pub core: usize,
    /// Whether the worker was held on its core (always true on the PC, where the OS places it).
    pub pinned: bool,
    pub grids: u64,
    pub secs: f64,
}

impl CoreResult {
    pub fn ms_per_grid(&self) -> f64 {
        if self.grids == 0 {
            f64::INFINITY
        } else {
            self.secs * 1000.0 / self.grids as f64
        }
    }
    pub fn samples_per_sec(&self) -> f64 {
        (self.grids * CHUNK_POINTS) as f64 / self.secs
    }
}

/// One core alone, then every core at once.
pub struct Report {
    pub single: CoreResult,
    pub all: Vec<CoreResult>,
}

fn continentalness_like() -> NoiseStack {
    NormalNoise::create_parity(-9, &[1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0])
        .and_then(|noise| noise.create(&mut XoroshiroRandom::new(263)))
        .expect("a fixed, valid noise definition")
}

fn grid(noise: &NoiseStack, chunk: i32) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..5 {
        for k in 0..5 {
            for j in 0..49 {
                let x = f64::from(chunk * 16 + i * 4) * 0.25;
                let y = f64::from(j * 8 - 64) * 0.125;
                let z = f64::from(k * 4) * 0.25;
                sum += noise.get3(x, y, z);
            }
        }
    }
    sum
}

fn worker(core: usize, pin: impl Fn(usize) -> bool, run: Duration) -> CoreResult {
    let pinned = pin(core);
    let noise = continentalness_like();
    let start = Instant::now();
    let mut grids = 0u64;
    while start.elapsed() < run {
        black_box(grid(&noise, black_box(grids as i32)));
        grids += 1;
    }
    CoreResult {
        core,
        pinned,
        grids,
        secs: start.elapsed().as_secs_f64(),
    }
}

/// Runs one worker on core 0, then `cores` workers at once; `pin(core)` holds the calling
/// thread on that core and says whether it could.
pub fn run(cores: usize, pin: fn(usize) -> bool, run: Duration) -> Report {
    let single = std::thread::spawn(move || worker(0, pin, run))
        .join()
        .expect("worker");
    let handles: Vec<_> = (0..cores)
        .map(|core| std::thread::spawn(move || worker(core, pin, run)))
        .collect();
    let all = handles
        .into_iter()
        .map(|h| h.join().expect("worker"))
        .collect();
    Report { single, all }
}

impl Report {
    /// The report as log lines, each tagged with what bounds it, as the port's logs are.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let s = &self.single;
        out.push(format!(
            "[CPU-bound] noise, 1 core: {:.2} ms per chunk grid ({} samples), {:.0} samples/s (double-precision maths on one core)",
            s.ms_per_grid(),
            CHUNK_POINTS,
            s.samples_per_sec()
        ));
        for c in &self.all {
            out.push(format!(
                "[CPU-bound] noise, core {}{}: {:.2} ms per chunk grid, {:.0} samples/s",
                c.core,
                if c.pinned {
                    ""
                } else {
                    " (NOT pinned: core unavailable)"
                },
                c.ms_per_grid(),
                c.samples_per_sec()
            ));
        }
        let total: f64 = self.all.iter().map(CoreResult::samples_per_sec).sum();
        let scaling = total / s.samples_per_sec();
        let ideal = self.all.len() as f64;
        let cause = if scaling >= 0.85 * ideal {
            "balanced: every core does its share".to_owned()
        } else if self.all.iter().any(|c| !c.pinned) {
            "a worker could not get its own core, so two share one".to_owned()
        } else {
            "below ideal: cores contend for memory bandwidth or the system heap's lock".to_owned()
        };
        out.push(format!(
            "[CPU-bound] noise, {} cores: {:.0} samples/s in all, {:.2}x one core (ideal {:.2}x): {}",
            self.all.len(),
            total,
            scaling,
            ideal,
            cause
        ));
        out
    }
}

//! Steady-noise remover that runs ahead of RNNoise.
//!
//! RNNoise removes fans, hum and rumble very well but tends to mistake hiss
//! (mic preamps, air conditioning) for speech and let it through. This learns
//! the background level of each frequency from its quietest moments over the
//! last 1.5 s, and turns down whatever isn't rising above it.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

const N: usize = 480;
const HOP: usize = N / 2;
const BINS: usize = N / 2 + 1;
/// Samples of delay this adds (5 ms).
pub const DELAY: usize = HOP;

/// 6 x 250 ms of history for the background estimate.
const BLOCKS: usize = 6;
const BLOCK_HOPS: usize = 50;
/// The minimum of a fluctuating level sits below its average by about this.
const MIN_TO_MEAN: f32 = 2.0;
/// Never remove more than 24 dB, which avoids a watery sound.
const FLOOR: f32 = 0.063;

pub struct Hiss {
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    window: [f32; N],
    input: [f32; N],
    overlap: [f32; HOP],
    time: Vec<f32>,
    spec: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    level: [f32; BINS],
    mins: [[f32; BINS]; BLOCKS],
    block: usize,
    hops: usize,
    /// Hops left before the level can be trusted.
    warmup: u32,
    /// Cleaned-to-noise ratio of the previous hop.
    prev: [f32; BINS],
}

impl Hiss {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let (fwd, inv) = (planner.plan_fft_forward(N), planner.plan_fft_inverse(N));
        let scratch = vec![Complex::default(); fwd.get_scratch_len().max(inv.get_scratch_len())];
        Self {
            window: std::array::from_fn(|i| (std::f32::consts::PI * i as f32 / N as f32).sin()),
            input: [0.0; N],
            overlap: [0.0; HOP],
            time: fwd.make_input_vec(),
            spec: fwd.make_output_vec(),
            scratch,
            level: [0.0; BINS],
            mins: [[f32::MAX; BINS]; BLOCKS],
            block: 0,
            hops: 0,
            warmup: 8,
            prev: [0.0; BINS],
            fwd,
            inv,
        }
    }

    /// Filter in place (length must be a multiple of 240). Returns true if
    /// anything rose clearly above the background.
    pub fn process(&mut self, samples: &mut [f32]) -> bool {
        let mut active = false;
        for chunk in samples.chunks_exact_mut(HOP) {
            active |= self.hop(chunk);
        }
        active
    }

    fn hop(&mut self, io: &mut [f32]) -> bool {
        self.input.copy_within(HOP.., 0);
        self.input[HOP..].copy_from_slice(io);
        for ((t, s), w) in self.time.iter_mut().zip(&self.input).zip(&self.window) {
            *t = s * w;
        }
        // Lengths are fixed, so these can't fail.
        let _ = self.fwd.process_with_scratch(&mut self.time, &mut self.spec, &mut self.scratch);

        let mut power = [0.0f32; BINS];
        for (p, c) in power.iter_mut().zip(&self.spec) {
            *p = c.norm_sqr() + 1e-12;
        }
        if self.hops == BLOCK_HOPS {
            self.hops = 0;
            self.block = (self.block + 1) % BLOCKS;
            self.mins[self.block] = [f32::MAX; BINS];
        }
        self.hops += 1;

        let mut above = 0;
        for k in 0..BINS {
            let (lo, hi) = (k.saturating_sub(1), (k + 1).min(BINS - 1));
            let around = 0.25 * (power[lo] + power[hi]) + 0.5 * power[k];
            let level = &mut self.level[k];
            *level = if self.warmup > 6 { around } else { *level * 0.8 + around * 0.2 };
            // The first window is half empty; letting it in would make the
            // background look too quiet, and hiss leak, for 1.5 s. Until then
            // the background counts as infinitely loud and nothing passes.
            if self.warmup == 0 {
                self.mins[self.block][k] = self.mins[self.block][k].min(*level);
            }
            let noise = self.mins.iter().map(|m| m[k]).fold(f32::MAX, f32::min) * MIN_TO_MEAN;

            // 200 Hz to 8 kHz, where voices are.
            if (2..80).contains(&k) && *level > noise * 4.0 {
                above += 1;
            }
            // Wiener gain with a "decision-directed" ratio: mostly the last
            // hop's result, so noise doesn't flicker into musical tones.
            let now = power[k] / noise;
            let ratio = 0.96 * self.prev[k] + 0.04 * (now - 1.0).max(0.0);
            let gain = (ratio / (1.0 + ratio)).max(FLOOR);
            self.prev[k] = gain * gain * now;
            self.spec[k] *= gain;
        }

        self.warmup = self.warmup.saturating_sub(1);

        // The inverse transform requires these two to be purely real.
        self.spec[0].im = 0.0;
        self.spec[BINS - 1].im = 0.0;
        let _ = self.inv.process_with_scratch(&mut self.spec, &mut self.time, &mut self.scratch);
        let scale = 1.0 / N as f32;
        for i in 0..HOP {
            io[i] = self.overlap[i] + self.time[i] * self.window[i] * scale;
            self.overlap[i] = self.time[i + HOP] * self.window[i + HOP] * scale;
        }
        above >= 5
    }
}

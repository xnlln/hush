//! Pure signal processing: hiss filter, RNNoise, strength control, and the tiny
//! resampler that keeps two devices with different clocks in step.

use nnnoiseless::DenoiseState;

use crate::hiss::{self, Hiss};

pub const RATE: u32 = 48_000;
/// RNNoise works on 10 ms frames.
pub const FRAME: usize = DenoiseState::FRAME_SIZE;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    /// Pass the microphone through untouched.
    Off = 0,
    /// Remove most noise but keep some room sound (about -12 dB).
    Light = 1,
    /// Everything the hiss filter and RNNoise can remove.
    Normal = 2,
    /// As Normal, and also turn down everything between words.
    Strong = 3,
}

impl Mode {
    pub fn from_u8(v: u8) -> Mode {
        match v {
            0 => Mode::Off,
            1 => Mode::Light,
            3 => Mode::Strong,
            _ => Mode::Normal,
        }
    }

    /// (cleaned, original) mix.
    fn gains(self) -> (f32, f32) {
        match self {
            Mode::Off => (0.0, 1.0),
            Mode::Light => (0.75, 0.25),
            Mode::Normal | Mode::Strong => (1.0, 0.0),
        }
    }
}

/// Delay of the cleaned signal: one RNNoise frame plus the hiss filter.
pub const DELAY: usize = FRAME + hiss::DELAY;

const SPEECH: f32 = 0.5;
/// Keep the gate open this many frames after the last speech.
const HOLD_FRAMES: u32 = 35;
const GATE_FLOOR: f32 = 0.08;

pub struct Denoiser {
    hiss: Hiss,
    state: Box<DenoiseState<'static>>,
    /// The original signal, delayed to line up with the cleaned one.
    past: [f32; DELAY],
    wet: f32,
    dry: f32,
    gate: f32,
    hold: u32,
}

impl Denoiser {
    pub fn new(mode: Mode) -> Self {
        let (wet, dry) = mode.gains();
        Self {
            hiss: Hiss::new(),
            state: DenoiseState::new(),
            past: [0.0; DELAY],
            wet,
            dry,
            gate: 1.0,
            hold: HOLD_FRAMES,
        }
    }

    /// Clean one frame of -1..1 samples in place. All gain changes are ramped
    /// across the frame, so switching modes mid-call doesn't click.
    ///
    /// Returns whether speech is present, or `None` when off.
    pub fn process(&mut self, frame: &mut [f32; FRAME], mode: Mode) -> Option<bool> {
        let (wet1, dry1) = mode.gains();
        let (wet0, dry0) = (self.wet, self.dry);
        let gate0 = self.gate;
        let mut clean = [0.0f32; FRAME];

        let mut original = [0.0f32; DELAY + FRAME];
        original[..DELAY].copy_from_slice(&self.past);
        original[DELAY..].copy_from_slice(frame);
        self.past.copy_from_slice(&original[FRAME..]);

        // When off, none of the processing runs at all.
        if wet0 > 0.0 || wet1 > 0.0 {
            let mut input = [0.0f32; FRAME];
            for (o, s) in input.iter_mut().zip(frame.iter()) {
                *o = s * 32768.0;
            }
            let audible = self.hiss.process(&mut input);
            let speech = self.state.process_frame(&mut clean, &input);
            self.hold = if audible && speech > SPEECH { HOLD_FRAMES } else { self.hold.saturating_sub(1) };
        }
        self.gate = if mode != Mode::Strong || self.hold > 0 {
            1.0 // opens within one frame so word starts survive
        } else {
            (gate0 * 0.88).max(GATE_FLOOR)
        };

        let step = 1.0 / FRAME as f32;
        for i in 0..FRAME {
            let t = (i + 1) as f32 * step;
            let wet = (wet0 + (wet1 - wet0) * t) * (gate0 + (self.gate - gate0) * t);
            let dry = dry0 + (dry1 - dry0) * t;
            let out = clean[i] * (1.0 / 32768.0) * wet + original[i] * dry;
            frame[i] = out.clamp(-1.0, 1.0);
        }
        (self.wet, self.dry) = (wet1, dry1);
        (mode != Mode::Off).then_some(self.hold > 0)
    }
}

/// Resampler for ratios within a fraction of a percent of 1.
///
/// The mic and the output run on separate crystals. Without correction the
/// buffer between them slowly fills or drains and eventually crackles.
pub struct Drift {
    hist: [f32; 4],
    pos: f64,
    smoothed: f64,
}

impl Drift {
    pub fn new() -> Self {
        Self { hist: [0.0; 4], pos: 0.0, smoothed: 0.0 }
    }

    /// `error` is how many frames too many are buffered. Returns the input
    /// step to use for this frame.
    pub fn steer(&mut self, error: f64) -> f64 {
        self.smoothed += (error - self.smoothed) * 0.03;
        1.0 + (self.smoothed * 1e-5).clamp(-0.005, 0.005)
    }

    pub fn push(&mut self, input: &[f32], step: f64, out: &mut Vec<f32>) {
        for &x in input {
            self.hist = [self.hist[1], self.hist[2], self.hist[3], x];
            while self.pos < 1.0 {
                out.push(hermite(&self.hist, self.pos as f32));
                self.pos += step;
            }
            self.pos -= 1.0;
        }
    }
}

fn hermite(h: &[f32; 4], t: f32) -> f32 {
    let c1 = 0.5 * (h[2] - h[0]);
    let c2 = h[0] - 2.5 * h[1] + 2.0 * h[2] - 0.5 * h[3];
    let c3 = 0.5 * (h[3] - h[0]) + 1.5 * (h[1] - h[2]);
    ((c3 * t + c2) * t + c1) * t + h[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }
    fn db(a: f32, b: f32) -> f32 {
        20.0 * (a.max(1e-9) / b.max(1e-9)).log10()
    }
    fn noise(n: usize) -> Vec<f32> {
        let mut s = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32 - 0.5) * 0.1
            })
            .collect()
    }
    fn run(mode: Mode, x: &[f32]) -> Vec<f32> {
        let mut d = Denoiser::new(mode);
        let mut out = Vec::new();
        for c in x.chunks_exact(FRAME) {
            let mut f: [f32; FRAME] = c.try_into().unwrap();
            d.process(&mut f, mode);
            out.extend(f);
        }
        out
    }

    #[test]
    fn steady_noise_is_removed_and_strength_is_ordered() {
        let x = noise(RATE as usize * 4);
        let tail = RATE as usize * 2;
        let cut = |m| db(rms(&run(m, &x)[tail..]), rms(&x[tail..]));
        let (light, normal, strong) = (cut(Mode::Light), cut(Mode::Normal), cut(Mode::Strong));
        println!("light {light:.1} dB, normal {normal:.1} dB, strong {strong:.1} dB");
        assert!(light < -8.0 && light > -16.0);
        assert!(normal < -20.0);
        assert!(strong < normal - 10.0);
    }

    /// The mic is opened afresh for every call, so start-up matters.
    #[test]
    fn hiss_does_not_leak_when_the_mic_opens() {
        let x = noise(RATE as usize * 2);
        let (a, b) = (RATE as usize / 4, RATE as usize);
        let cut = db(rms(&run(Mode::Normal, &x)[a..b]), rms(&x[a..b]));
        println!("first second {cut:.1} dB");
        assert!(cut < -18.0);
    }

    #[test]
    fn off_is_a_pure_delay() {
        let x = noise(FRAME * 10);
        let y = run(Mode::Off, &x);
        assert_eq!(&y[DELAY..], &x[..FRAME * 10 - DELAY]);
    }

    /// The dry path must line up with the cleaned one or Light would sound hollow.
    #[test]
    fn cleaned_audio_has_the_expected_delay() {
        // Harmonic, syllable-modulated: close enough to a voice to get through.
        let x: Vec<f32> = (0..RATE as usize * 3)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let env = 0.5 - 0.5 * (TAU * 4.0 * t).cos();
                let f0 = 140.0 + 15.0 * (TAU * 1.5 * t).sin();
                (1..20).map(|h| (TAU * f0 * h as f32 * t).sin() / h as f32).sum::<f32>() * env * 0.15
            })
            .collect();
        let y = run(Mode::Normal, &x);
        let (a, b) = (RATE as usize, RATE as usize * 2);
        let best = (0..FRAME * 3)
            .max_by(|&p, &q| {
                let c = |lag: usize| (a..b).map(|i| y[i] * x[i - lag]).sum::<f32>();
                c(p).total_cmp(&c(q))
            })
            .unwrap();
        println!("lag {best}, voice level {:.1} dB", db(rms(&y[a..b]), rms(&x[a..b])));
        assert!((best as i32 - DELAY as i32).abs() <= 4);
        assert!(db(rms(&y[a..b]), rms(&x[a..b])) > -6.0);
    }

    #[test]
    fn switching_modes_does_not_click() {
        let x: Vec<f32> =
            (0..FRAME * 60).map(|i| (TAU * 200.0 * i as f32 / RATE as f32).sin() * 0.3).collect();
        let mut d = Denoiser::new(Mode::Off);
        let mut out = Vec::new();
        for (n, c) in x.chunks_exact(FRAME).enumerate() {
            let mut f: [f32; FRAME] = c.try_into().unwrap();
            d.process(&mut f, Mode::from_u8((n / 10 % 4) as u8));
            out.extend(f);
        }
        let jump = out[FRAME * 3..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        println!("largest step {jump}");
        assert!(jump < 0.03);
    }

    /// Simulate a mic and output whose clocks differ by 200 ppm for 5 minutes.
    #[test]
    fn drift_correction_keeps_the_buffer_steady() {
        for ppm in [-200.0, 200.0] {
            let (mut d, mut out) = (Drift::new(), Vec::new());
            let target = 720.0;
            let mut fill = target;
            for n in 0..30_000 {
                out.clear();
                let step = d.steer(fill - target);
                d.push(&[0.0; FRAME], step, &mut out);
                fill += out.len() as f64 - FRAME as f64 * (1.0 + ppm * 1e-6);
                if n > 1000 {
                    assert!((fill - target).abs() < 60.0, "fill {fill}");
                }
            }
        }
    }

    /// Not a pass/fail test: cleans a recording for measuring or listening.
    /// Set HUSH_IN and HUSH_OUT to raw 48 kHz mono f32 files.
    #[test]
    #[ignore]
    fn clean_file() {
        let Ok(input) = std::env::var("HUSH_IN") else { return };
        let bytes = std::fs::read(input).unwrap();
        let x: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        for m in [Mode::Light, Mode::Normal, Mode::Strong] {
            let y: Vec<u8> = run(m, &x).iter().flat_map(|s| s.to_le_bytes()).collect();
            std::fs::write(format!("{}.{m:?}", std::env::var("HUSH_OUT").unwrap()), y).unwrap();
        }
        for style in crate::studio::Style::ALL {
            let mut d = Denoiser::new(Mode::Normal);
            let mut st = crate::studio::Studio::new(style, 0.0);
            let mut y: Vec<u8> = Vec::new();
            for c in x.chunks_exact(FRAME) {
                let mut f: [f32; FRAME] = c.try_into().unwrap();
                let voice = d.process(&mut f, Mode::Normal);
                st.process(&mut f, style, voice);
                y.extend(f.iter().flat_map(|s| s.to_le_bytes()));
            }
            std::fs::write(format!("{}.studio{style:?}", std::env::var("HUSH_OUT").unwrap()), y).unwrap();
        }
    }

    #[test]
    fn resampler_is_transparent() {
        let x: Vec<f32> = (0..RATE).map(|i| (TAU * 1000.0 * i as f32 / RATE as f32).sin()).collect();
        let (mut d, mut out) = (Drift::new(), Vec::new());
        d.push(&x, 1.001, &mut out);
        let err: Vec<f32> = (10..out.len() - 10)
            .map(|i| out[i] - (TAU * 1000.0 * (i as f32 * 1.001 - 2.0) / RATE as f32).sin())
            .collect();
        println!("error {:.1} dB", db(rms(&err), 0.707));
        assert!(db(rms(&err), 0.707) < -40.0);
    }
}

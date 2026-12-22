//! "Studio sound": what a mixing desk does to a voice, after noise removal.
//!
//! rumble filter -> auto level -> EQ -> de-esser -> compressor -> soft limiter
//!
//! Everything works on the current sample only, so it adds no delay.

use std::f32::consts::TAU;

use crate::dsp::{FRAME, RATE};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Style {
    Off = 0,
    /// Even volume and a little clarity.
    Natural = 1,
    /// Fuller lows, smooth highs: podcast.
    Warm = 2,
    /// Deep, bright and dense: radio host.
    Radio = 3,
}

impl Style {
    pub const ALL: [Style; 4] = [Style::Off, Style::Natural, Style::Warm, Style::Radio];

    pub fn from_u8(v: u8) -> Style {
        Self::ALL.into_iter().find(|s| *s as u8 == v).unwrap_or(Style::Off)
    }

    fn preset(self) -> Preset {
        match self {
            Style::Off | Style::Natural => {
                Preset { low: 0.0, mud: -2.0, presence: 2.0, air: 1.5, ratio: 2.0, makeup: 7.0 }
            }
            Style::Warm => {
                Preset { low: 3.5, mud: -3.0, presence: 2.5, air: 2.0, ratio: 3.0, makeup: 9.0 }
            }
            Style::Radio => {
                Preset { low: 5.5, mud: -4.0, presence: 4.0, air: 3.5, ratio: 4.5, makeup: 11.0 }
            }
        }
    }
}

/// EQ and makeup gains in dB.
struct Preset {
    low: f32,
    mud: f32,
    presence: f32,
    air: f32,
    ratio: f32,
    makeup: f32,
}

fn from_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}
fn power_db(p: f32) -> f32 {
    10.0 * (p + 1e-12).log10()
}

/// Second-order filter; formulas from the RBJ Audio EQ Cookbook.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 3]) -> Self {
        Self { b: b.map(|x| x / a[0]), a: [a[1] / a[0], a[2] / a[0]], z: [0.0; 2] }
    }
    /// (cos w, alpha)
    fn angle(hz: f32, q: f32) -> (f32, f32) {
        let w = TAU * hz / RATE as f32;
        (w.cos(), w.sin() / (2.0 * q))
    }
    fn highpass(hz: f32) -> Self {
        let (c, al) = Self::angle(hz, 0.707);
        let k = (1.0 + c) / 2.0;
        Self::new([k, -2.0 * k, k], [1.0 + al, -2.0 * c, 1.0 - al])
    }
    fn bandpass(hz: f32, q: f32) -> Self {
        let (c, al) = Self::angle(hz, q);
        Self::new([al, 0.0, -al], [1.0 + al, -2.0 * c, 1.0 - al])
    }
    fn peak(hz: f32, q: f32, db: f32) -> Self {
        let (c, al) = Self::angle(hz, q);
        let g = from_db(db / 2.0);
        Self::new([1.0 + al * g, -2.0 * c, 1.0 - al * g], [1.0 + al / g, -2.0 * c, 1.0 - al / g])
    }
    /// `side` is 1 for a low shelf, -1 for a high shelf.
    fn shelf(hz: f32, db: f32, side: f32) -> Self {
        let (c, al) = Self::angle(hz, 0.707);
        let c = c * side;
        let g = from_db(db / 2.0);
        let r = 2.0 * g.sqrt() * al;
        let (p, m) = (g + 1.0, g - 1.0);
        Self::new(
            [g * (p - m * c + r), side * 2.0 * g * (m - p * c), g * (p - m * c - r)],
            [p + m * c + r, side * -2.0 * (m + p * c), p + m * c - r],
        )
    }
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The compressor and de-esser decide on a new gain this often (1/3 ms).
const BLOCK: usize = 16;
const THRESHOLD_DB: f32 = -26.0;
const KNEE_DB: f32 = 8.0;

/// The parts that differ between presets.
struct Tone {
    preset: Preset,
    eq: [Biquad; 4],
    ess: Biquad,
    ess_power: f32,
    ess_all: f32,
    ess_gain: f32,
    power: f32,
    reduction_db: f32,
    gain: f32,
}

impl Tone {
    fn new(style: Style) -> Self {
        let p = style.preset();
        Self {
            eq: [
                Biquad::shelf(150.0, p.low, 1.0),
                Biquad::peak(350.0, 1.0, p.mud),
                Biquad::peak(4000.0, 0.8, p.presence),
                Biquad::shelf(9000.0, p.air, -1.0),
            ],
            ess: Biquad::bandpass(6800.0, 1.0),
            ess_power: 0.0,
            ess_all: 0.0,
            ess_gain: 1.0,
            power: 0.0,
            reduction_db: 0.0,
            gain: from_db(p.makeup),
            preset: p,
        }
    }

    fn process(&mut self, frame: &mut [f32; FRAME]) {
        for block in frame.chunks_exact_mut(BLOCK) {
            for s in block.iter_mut() {
                let x = self.eq.iter_mut().fold(*s, |x, f| f.run(x));
                // De-esser: turn down only the "s" band, only while it dominates.
                let ess = self.ess.run(x);
                self.ess_power += (ess * ess - self.ess_power) * 0.01;
                self.ess_all += (x * x - self.ess_all) * 0.01;
                *s = x - (1.0 - self.ess_gain) * ess;
                self.power += (*s * *s - self.power) * 0.004; // about 5 ms
            }
            let share = self.ess_power / (self.ess_all + 1e-9);
            let cut = power_db(share / 0.2).clamp(0.0, 7.0);
            self.ess_gain += (from_db(-cut) - self.ess_gain) * 0.2;

            // Compressor: soft knee, fast attack, slow release.
            let over = power_db(self.power) - THRESHOLD_DB;
            let over = if over <= -KNEE_DB / 2.0 {
                0.0
            } else if over < KNEE_DB / 2.0 {
                (over + KNEE_DB / 2.0).powi(2) / (2.0 * KNEE_DB)
            } else {
                over
            };
            let want = over * (1.0 - 1.0 / self.preset.ratio);
            let speed = if want > self.reduction_db { 0.08 } else { 0.0025 };
            self.reduction_db += (want - self.reduction_db) * speed;

            let next = from_db(self.preset.makeup - self.reduction_db);
            let step = (next - self.gain) / BLOCK as f32;
            for s in block.iter_mut() {
                self.gain += step;
                *s = limit(*s * self.gain);
            }
        }
    }
}

/// Untouched up to -4.4 dBFS, then bends smoothly and never passes -0.4 dBFS.
fn limit(x: f32) -> f32 {
    const KNEE: f32 = 0.6;
    const ROOM: f32 = 0.35;
    let a = x.abs();
    if a <= KNEE { x } else { (KNEE + ROOM * ((a - KNEE) / ROOM).tanh()).copysign(x) }
}

/// Where the auto level brings speech before the compressor.
const TARGET_DB: f32 = -22.0;
const MAX_BOOST_DB: f32 = 24.0;
const MAX_CUT_DB: f32 = -12.0;

pub struct Studio {
    style: Style,
    rumble: Biquad,
    tone: Tone,
    /// Running power of your speech; 0 until some is heard.
    speech: f32,
    heard: u32,
    level_db: f32,
}

impl Studio {
    /// `level_db` is the volume correction learned earlier, so a new call
    /// doesn't start too quiet.
    pub fn new(style: Style, level_db: f32) -> Self {
        Self {
            style,
            rumble: Biquad::highpass(75.0),
            tone: Tone::new(style),
            speech: 0.0,
            heard: 0,
            level_db,
        }
    }

    pub fn level_db(&self) -> f32 {
        self.level_db
    }

    /// `voice` says whether the noise remover hears speech, if it's running.
    pub fn process(&mut self, frame: &mut [f32; FRAME], style: Style, voice: Option<bool>) {
        if style == Style::Off && self.style == Style::Off {
            return;
        }
        let dry = *frame;
        for s in frame.iter_mut() {
            *s = self.rumble.run(*s);
        }
        let from = from_db(self.level_db);
        self.follow_level(frame, voice);
        let step = (from_db(self.level_db) - from) / FRAME as f32;
        for (i, s) in frame.iter_mut().enumerate() {
            *s *= from + step * (i + 1) as f32;
        }

        if style == self.style {
            self.tone.process(frame);
            return;
        }
        // Style changed: play the old and new sound across each other once.
        let mut old = *frame;
        if self.style == Style::Off { old = dry } else { self.tone.process(&mut old) }
        self.tone = Tone::new(style);
        if style == Style::Off { *frame = dry } else { self.tone.process(frame) }
        for (i, (new, old)) in frame.iter_mut().zip(old).enumerate() {
            let t = (i + 1) as f32 / FRAME as f32;
            *new = old + (*new - old) * t;
        }
        self.style = style;
    }

    /// Slowly aim speech at the target. Pauses must not count, or the
    /// background would swell up whenever you stop talking.
    fn follow_level(&mut self, frame: &[f32; FRAME], voice: Option<bool>) {
        let p = frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32;
        let floor = if voice.is_some() { 1e-6 } else { 1e-4 }; // -60 or -40 dBFS
        if voice == Some(false) || p < floor {
            return;
        }
        if p < self.speech / 16.0 {
            // Quiet for speech. Let go gradually in case you moved back.
            self.speech *= 0.9988;
            return;
        }
        self.heard = (self.heard + 1).min(150);
        self.speech += (p - self.speech) / self.heard as f32;
        if self.heard < 10 {
            return; // too little to judge by
        }
        let want = (TARGET_DB - power_db(self.speech)).clamp(MAX_CUT_DB, MAX_BOOST_DB);
        self.level_db += (want - self.level_db).clamp(-0.15, 0.1); // per 10 ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(x: &[f32]) -> f32 {
        power_db(x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32)
    }
    /// Voice-like: harmonics with a syllable rhythm.
    fn voice(seconds: usize, level: f32) -> Vec<f32> {
        (0..RATE as usize * seconds)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let env = 0.5 - 0.5 * (TAU * 4.0 * t).cos();
                (1..20).map(|h| (TAU * 140.0 * h as f32 * t).sin() / h as f32).sum::<f32>() * env * level
            })
            .collect()
    }
    fn run(st: &mut Studio, style: impl Fn(usize) -> Style, x: &[f32], v: Option<bool>) -> Vec<f32> {
        let mut out = Vec::new();
        for (n, c) in x.chunks_exact(FRAME).enumerate() {
            let mut f: [f32; FRAME] = c.try_into().unwrap();
            st.process(&mut f, style(n), v);
            out.extend(f);
        }
        out
    }

    #[test]
    fn off_changes_nothing() {
        let x = voice(1, 0.2);
        assert_eq!(run(&mut Studio::new(Style::Off, 0.0), |_| Style::Off, &x, Some(true)), x);
    }

    #[test]
    fn quiet_and_loud_mics_end_up_equally_loud() {
        for style in &Style::ALL[1..] {
            let out = [0.015, 0.06, 0.4].map(|l| {
                let y = run(&mut Studio::new(*style, 0.0), |_| *style, &voice(8, l), Some(true));
                db(&y[RATE as usize * 5..])
            });
            println!("{style:?}: {out:.1?} dBFS");
            assert!(out.iter().all(|o| (o - out[1]).abs() < 1.5 && (-24.0..-12.0).contains(o)));
        }
    }

    #[test]
    fn never_clips_even_when_shouting_after_whispering() {
        let mut st = Studio::new(Style::Radio, 0.0);
        run(&mut st, |_| Style::Radio, &voice(5, 0.01), Some(true));
        let y = run(&mut st, |_| Style::Radio, &voice(1, 0.8), Some(true));
        assert!(y.iter().all(|s| s.abs() < 0.96));
    }

    #[test]
    fn background_does_not_swell_in_pauses() {
        for v in [Some(false), None] {
            let mut st = Studio::new(Style::Radio, 0.0);
            run(&mut st, |_| Style::Radio, &voice(5, 0.1), Some(true));
            let before = st.level_db();
            let hum: Vec<f32> = (0..RATE * 10).map(|i| (i as f32 * 0.05).sin() * 0.003).collect();
            run(&mut st, |_| Style::Radio, &hum, v);
            assert!((st.level_db() - before).abs() < 0.2);
        }
    }

    #[test]
    fn switching_styles_does_not_click() {
        let x: Vec<f32> =
            (0..FRAME * 200).map(|i| (TAU * 200.0 * i as f32 / RATE as f32).sin() * 0.1).collect();
        let y = run(&mut Studio::new(Style::Off, 0.0), |n| Style::from_u8((n / 20 % 4) as u8), &x, Some(true));
        let loudest = y.iter().fold(0f32, |m, s| m.max(s.abs()));
        let jump = y.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        // A clean 200 Hz sine moves at most 2.6 % of its peak per sample.
        println!("largest step {:.3} of peak", jump / loudest);
        assert!(jump / loudest < 0.05);
    }

    #[test]
    fn eq_has_the_intended_shape() {
        let gain = |style, hz: f32| {
            let mut t = Tone::new(style);
            let y: Vec<f32> = (0..RATE as usize)
                .map(|i| (TAU * hz * i as f32 / RATE as f32).sin())
                .map(|x| t.eq.iter_mut().fold(x, |x, f| f.run(x)))
                .collect();
            db(&y[RATE as usize / 2..]) + 3.01
        };
        for s in &Style::ALL[1..] {
            let g = [60.0, 120.0, 350.0, 1000.0, 4000.0, 14000.0].map(|hz| gain(*s, hz));
            println!("{s:?}: 60/120/350/1k/4k/14k Hz = {g:.1?} dB");
            let p = s.preset();
            assert!((g[0] - p.low).abs() < 1.0 && g[2] < -0.5 && g[4] > 1.5);
            assert!((g[5] - p.air).abs() < 1.2);
        }
    }
}

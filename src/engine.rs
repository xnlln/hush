//! The audio thread: microphone -> RNNoise -> virtual cable.
//!
//! One wakeup per 10 ms while someone is listening. When nobody is, the mic is
//! closed completely and only a slow check for listeners remains.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{PCWSTR, Result, implement, w};

use crate::WM_STATUS;
use crate::devices::{self, Listeners};
use crate::dsp::{DELAY, Denoiser, Drift, FRAME, Mode, RATE};
use crate::studio::{Studio, Style};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Status {
    Starting,
    Active,
    Idle,
    NoCable,
    NoMic,
    MicBlocked,
    Retrying,
}

impl Status {
    pub fn from_u8(v: u8) -> Status {
        use Status::*;
        [Starting, Active, Idle, NoCable, NoMic, MicBlocked, Retrying]
            .into_iter()
            .find(|s| *s as u8 == v)
            .unwrap_or(Starting)
    }
}

/// Counters shown by `--selftest`.
#[derive(Default)]
pub struct Stats {
    pub frames: AtomicU64,
    pub dsp_ns: AtomicU64,
    pub underruns: AtomicU64,
    pub drops: AtomicU64,
    /// Mic-to-output delay in microseconds, latest.
    pub delay_us: AtomicU64,
}

pub struct Shared {
    pub mode: AtomicU8,
    pub style: AtomicU8,
    /// Volume correction (dB, as bits) carried over between calls.
    level: AtomicU32,
    /// Endpoint id; empty means the Windows default.
    pub mic: Mutex<String>,
    /// Play to the headphones instead of the cable.
    pub monitor: AtomicBool,
    /// Self-test only: run everything but output silence.
    pub silent: bool,
    pub quit: AtomicBool,
    pub hwnd: AtomicIsize,
    pub stats: Stats,
    status: AtomicU8,
    wake: isize,
}

impl Shared {
    pub fn new(mode: Mode, style: Style, mic: String, silent: bool) -> Result<Arc<Self>> {
        let wake = unsafe { CreateEventW(None, false, false, None)? };
        Ok(Arc::new(Self {
            mode: AtomicU8::new(mode as u8),
            style: AtomicU8::new(style as u8),
            level: AtomicU32::new(0f32.to_bits()),
            mic: Mutex::new(mic),
            monitor: AtomicBool::new(silent),
            silent,
            quit: AtomicBool::new(false),
            hwnd: AtomicIsize::new(0),
            stats: Stats::default(),
            status: AtomicU8::new(Status::Starting as u8),
            wake: wake.0 as isize,
        }))
    }

    fn wake_handle(&self) -> HANDLE {
        HANDLE(self.wake as *mut _)
    }

    /// Make the audio thread look at the settings and devices again.
    pub fn wake(&self) {
        unsafe {
            let _ = SetEvent(self.wake_handle());
        }
    }

    pub fn status(&self) -> Status {
        Status::from_u8(self.status.load(Relaxed))
    }

    fn set_status(&self, s: Status) {
        if self.status.swap(s as u8, Relaxed) != s as u8 {
            let hwnd = HWND(self.hwnd.load(Relaxed) as *mut _);
            if !hwnd.is_invalid() {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_STATUS, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    /// Sleep until woken; true if something may have changed.
    fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.wake_handle(), ms) == WAIT_OBJECT_0 }
    }
}

/// Wakes the audio thread when devices come, go or change default.
#[implement(IMMNotificationClient)]
struct DeviceWatch(Arc<Shared>);

impl IMMNotificationClient_Impl for DeviceWatch_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        self.0.wake();
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        self.0.wake();
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        self.0.wake();
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, _: EDataFlow, _: ERole, _: &PCWSTR) -> Result<()> {
        self.0.wake();
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct Route {
    mic: String,
    out: String,
    /// Recording side of the cable; `None` when playing to headphones.
    heard_at: Option<String>,
}

fn route(en: &IMMDeviceEnumerator, sh: &Shared) -> std::result::Result<Route, Status> {
    let wanted = sh.mic.lock().unwrap().clone();
    let (out, heard_at) = if sh.monitor.load(Relaxed) {
        (devices::pick_headphones(en).ok_or(Status::Retrying)?.id, None)
    } else {
        let (input, output) = devices::find_cable(en).ok_or(Status::NoCable)?;
        (input.id, Some(output.id))
    };
    let mic = devices::pick_mic(en, &wanted).ok_or(Status::NoMic)?.id;
    Ok(Route { mic, out, heard_at })
}

const IDLE_POLL_MS: u32 = 500;
/// Keep the mic open this long after the last listener leaves.
const LINGER: Duration = Duration::from_secs(3);

pub fn run(sh: Arc<Shared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let en = loop {
        match devices::enumerator() {
            Ok(en) => break en,
            Err(_) => {
                sh.wait(3000);
            }
        }
        if sh.quit.load(Relaxed) {
            return;
        }
    };
    let watch: IMMNotificationClient = DeviceWatch(sh.clone()).into();
    unsafe {
        let _ = en.RegisterEndpointNotificationCallback(&watch);
    }

    while !sh.quit.load(Relaxed) {
        let route = match route(&en, &sh) {
            Ok(r) => r,
            Err(s) => {
                // Device notifications wake us; the timeout is only a fallback.
                sh.set_status(s);
                sh.wait(30_000);
                continue;
            }
        };
        if let Err(e) = follow(&en, &sh, &route) {
            sh.set_status(if e.code() == E_ACCESSDENIED { Status::MicBlocked } else { Status::Retrying });
            sh.wait(2000);
        }
    }
    unsafe {
        let _ = en.UnregisterEndpointNotificationCallback(&watch);
    }
}

/// Stream whenever somebody listens, until the route changes.
fn follow(en: &IMMDeviceEnumerator, sh: &Shared, r: &Route) -> Result<()> {
    let listeners = r.heard_at.as_ref().map(|id| Listeners::new(en, id)).transpose()?;
    loop {
        if let Some(l) = &listeners {
            while !l.any()? {
                sh.set_status(Status::Idle);
                if sh.wait(IDLE_POLL_MS) {
                    return Ok(());
                }
            }
        }
        if stream(en, sh, r, listeners.as_ref())? {
            return Ok(());
        }
    }
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Asks Windows to schedule this thread like other audio software, so a game
/// using every core doesn't make the voice crackle.
struct Priority(Option<HANDLE>);
impl Priority {
    fn new() -> Self {
        let mut task = 0;
        Self(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task).ok() })
    }
}
impl Drop for Priority {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

fn float_format(channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: channels,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * channels as u32 * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

const BUFFER_100NS: i64 = 2_000_000; // 200 ms, a ceiling rather than the delay
const CONVERT: u32 = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
/// Audio kept queued ahead of the output device: starts at 15 ms and grows
/// only on machines or devices that turn out to need more.
const CUSHION_MIN: u32 = 720;
const CUSHION_STEP: u32 = 240;
const CUSHION_MAX: u32 = 2880;

fn qpc_100ns() -> i64 {
    let (mut t, mut f) = (0, 1);
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (t as i128 * 10_000_000 / f.max(1) as i128) as i64
}

/// Returns true if the route should be worked out again, false if everyone
/// stopped listening.
fn stream(
    en: &IMMDeviceEnumerator,
    sh: &Shared,
    r: &Route,
    listeners: Option<&Listeners>,
) -> Result<bool> {
    unsafe {
        let ready = Event(CreateEventW(None, false, false, None)?);

        let mic: IAudioClient = devices::open(en, &r.mic)?.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | CONVERT;
        mic.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_100NS, 0, &float_format(1), None)?;
        mic.SetEventHandle(ready.0)?;
        let capture: IAudioCaptureClient = mic.GetService()?;

        let out: IAudioClient = devices::open(en, &r.out)?.Activate(CLSCTX_ALL, None)?;
        out.Initialize(AUDCLNT_SHAREMODE_SHARED, CONVERT, BUFFER_100NS, 0, &float_format(2), None)?;
        let out_size = out.GetBufferSize()?;
        let render: IAudioRenderClient = out.GetService()?;

        let _priority = Priority::new();
        let mut denoiser = Denoiser::new(Mode::from_u8(sh.mode.load(Relaxed)));
        let mut studio = Studio::new(
            Style::from_u8(sh.style.load(Relaxed)),
            f32::from_bits(sh.level.load(Relaxed)),
        );
        let mut drift = Drift::new();
        let mut frame = [0.0f32; FRAME];
        let mut filled = 0;
        let mut ready_audio: Vec<f32> = Vec::with_capacity(FRAME * 8);
        let mut cushion = CUSHION_MIN;
        let mut started = false;
        let mut last_check = Instant::now();
        let mut last_heard = Instant::now();
        let mut captured_at = 0i64;

        mic.Start()?;
        let handles = [sh.wake_handle(), ready.0];
        loop {
            let hit = WaitForMultipleObjects(&handles, false, 2000);
            if hit == WAIT_OBJECT_0 {
                if sh.quit.load(Relaxed) || route(en, sh).ok().as_ref() != Some(r) {
                    return Ok(true);
                }
                continue;
            }
            if hit == WAIT_TIMEOUT {
                // Mic went quiet at the driver level, e.g. after sleep.
                return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
            }
            if hit == WAIT_FAILED {
                return Err(windows::core::Error::from_thread());
            }

            let mode = Mode::from_u8(sh.mode.load(Relaxed));
            let style = Style::from_u8(sh.style.load(Relaxed));
            ready_audio.clear();
            let queued = if started { out.GetCurrentPadding()? } else { cushion };
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags, mut qpc) = (std::ptr::null_mut(), 0, 0, 0u64);
                capture.GetBuffer(&mut data, &mut n, &mut flags, None, Some(&mut qpc))?;
                captured_at = qpc as i64;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let samples = std::slice::from_raw_parts(data as *const f32, n as usize);
                for &s in samples {
                    frame[filled] = if silent { 0.0 } else { s };
                    filled += 1;
                    if filled == FRAME {
                        filled = 0;
                        let t = Instant::now();
                        let voice = denoiser.process(&mut frame, mode);
                        studio.process(&mut frame, style, voice);
                        sh.level.store(studio.level_db().to_bits(), Relaxed);
                        sh.stats.dsp_ns.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
                        sh.stats.frames.fetch_add(1, Relaxed);
                        let step = drift.steer(queued as f64 - cushion as f64);
                        drift.push(&frame, step, &mut ready_audio);
                    }
                }
                capture.ReleaseBuffer(n)?;
            }

            if !ready_audio.is_empty() {
                // Top up with silence at the start, or after running dry.
                let mut lead = 0;
                if !started {
                    lead = cushion;
                } else if queued == 0 {
                    cushion = (cushion + CUSHION_STEP).min(CUSHION_MAX);
                    lead = cushion;
                    drift = Drift::new();
                    sh.stats.underruns.fetch_add(1, Relaxed);
                }
                let pending = if started { queued } else { 0 };
                let total = lead + ready_audio.len() as u32;
                if pending > cushion + 2400 || pending + total > out_size {
                    // Far behind (the output stalled): skip rather than lag.
                    sh.stats.drops.fetch_add(1, Relaxed);
                } else {
                    let p = render.GetBuffer(total)? as *mut f32;
                    let buf = std::slice::from_raw_parts_mut(p, total as usize * 2);
                    let (head, body) = buf.split_at_mut(lead as usize * 2);
                    head.fill(0.0);
                    for (o, &s) in body.chunks_exact_mut(2).zip(&ready_audio) {
                        o.fill(if sh.silent { 0.0 } else { s });
                    }
                    render.ReleaseBuffer(total, 0)?;
                }
                if !started {
                    out.Start()?;
                    started = true;
                    sh.set_status(Status::Active);
                }
                if sh.silent {
                    // Age of the newest packet's first sample, plus what is
                    // queued ahead of it, plus the noise removal's own delay.
                    let ahead = (pending + lead) as i64 * 625 / 3;
                    let delay = qpc_100ns() - captured_at + ahead + DELAY as i64 * 625 / 3;
                    sh.stats.delay_us.store((delay / 10).max(0) as u64, Relaxed);
                }
            }

            if let Some(l) = listeners
                && last_check.elapsed() > Duration::from_secs(1)
            {
                last_check = Instant::now();
                if l.any()? {
                    last_heard = last_check;
                } else if last_heard.elapsed() > LINGER {
                    return Ok(false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a real microphone: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn listener_detection_follows_a_real_recording() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en = devices::enumerator().unwrap();
            let mic = devices::pick_mic(&en, "").unwrap();
            let l = Listeners::new(&en, &mic.id).unwrap();
            // Other programs may be recording too, so look for the change.
            let before = l.count().unwrap();
            let c: IAudioClient =
                devices::open(&en, &mic.id).unwrap().Activate(CLSCTX_ALL, None).unwrap();
            c.Initialize(AUDCLNT_SHAREMODE_SHARED, CONVERT, BUFFER_100NS, 0, &float_format(1), None)
                .unwrap();
            c.Start().unwrap();
            assert_eq!(l.count().unwrap(), before + 1);
            c.Stop().unwrap();
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(l.count().unwrap(), before);
        }
    }

    /// Needs VB-CABLE and a running Hush, ideally idle. Acts like a call:
    /// listens to the cable, checks levels only, and hangs up.
    #[test]
    #[ignore]
    fn cable_end_to_end() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en = devices::enumerator().unwrap();
            let (_, cable) = devices::find_cable(&en).expect("VB-CABLE");
            let mic = devices::pick_mic(&en, "").unwrap();
            println!("mic: {}, cable: {}", mic.name, cable.name);
            let on_mic = Listeners::new(&en, &mic.id).unwrap();
            let on_cable = Listeners::new(&en, &cable.id).unwrap();
            println!("already listening to the cable: {}", on_cable.count().unwrap());
            // During a real call only the audio can be checked.
            let shared = on_cable.any().unwrap();
            let idle = on_mic.count().unwrap();

            let c: IAudioClient =
                devices::open(&en, &cable.id).unwrap().Activate(CLSCTX_ALL, None).unwrap();
            c.Initialize(AUDCLNT_SHAREMODE_SHARED, CONVERT, BUFFER_100NS, 0, &float_format(1), None)
                .unwrap();
            let cap: IAudioCaptureClient = c.GetService().unwrap();
            c.Start().unwrap();
            let t = Instant::now();
            let mut late = false;
            let (mut opened, mut first_sound) = (None, None);
            let (mut frames, mut zeros, mut gap, mut peak) = (0u32, 0u32, 0u32, 0f32);
            while t.elapsed() < Duration::from_secs(15) {
                std::thread::sleep(Duration::from_millis(20));
                if opened.is_none() && on_mic.count().unwrap() > idle {
                    opened = Some(t.elapsed());
                }
                while cap.GetNextPacketSize().unwrap() > 0 {
                    let (mut p, mut n, mut f) = (std::ptr::null_mut(), 0, 0);
                    cap.GetBuffer(&mut p, &mut n, &mut f, None, None).unwrap();
                    let silent = f & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                    for &x in std::slice::from_raw_parts(p as *const f32, n as usize) {
                        let x = if silent { 0.0 } else { x };
                        if x != 0.0 && first_sound.is_none() {
                            first_sound = Some(t.elapsed());
                        }
                        if first_sound.is_some() {
                            frames += 1;
                            zeros = if x == 0.0 { zeros + 1 } else { 0 };
                            gap = gap.max(zeros);
                            // Start-up may hiccup once; after that it must not.
                            if zeros == 240 {
                                println!("dropout at {:.2} s", frames as f32 / RATE as f32);
                                late |= frames > RATE;
                            }
                            peak = peak.max(x.abs());
                        }
                    }
                    cap.ReleaseBuffer(n).unwrap();
                }
            }
            c.Stop().unwrap();
            println!("mic opened after {opened:?}, first sound after {first_sound:?}");
            println!("{:.1} s of audio, peak {:.1} dB, longest dropout {:.1} ms",
                frames as f32 / RATE as f32, 20.0 * peak.max(1e-9).log10(), gap as f32 / 48.0);
            std::thread::sleep(LINGER + Duration::from_secs(2));
            println!("mic closed again: {}", on_mic.count().unwrap() == idle);
            assert!(!late, "dropout mid-call");
            assert!(first_sound.is_some());
            assert!(shared || opened.is_some());
            assert!(shared || on_mic.count().unwrap() == idle);
        }
    }
}

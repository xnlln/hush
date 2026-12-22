//! `hush --selftest [seconds]`: run the real audio path from the microphone to
//! the default output, but play silence, and print what it cost.

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

use crate::dsp::Mode;
use crate::engine::{self, Shared};
use crate::studio::Style;

fn cpu_seconds() -> f64 {
    let (mut a, mut b, mut k, mut u) = <(FILETIME, FILETIME, FILETIME, FILETIME)>::default();
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
    }
    let s = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    s(k) + s(u)
}

fn private_mb() -> f64 {
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = std::mem::size_of_val(&m) as u32;
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast(), size);
    }
    m.PrivateUsage as f64 / 1048576.0
}

pub fn run(seconds: u64) {
    let sh = Shared::new(Mode::Strong, Style::Radio, String::new(), true).expect("event");
    let thread = std::thread::spawn({
        let sh = sh.clone();
        move || engine::run(sh)
    });
    // Leave device start-up out of the measurement.
    std::thread::sleep(Duration::from_secs(2));
    let (t0, c0, f0) = (Instant::now(), cpu_seconds(), sh.stats.frames.load(Relaxed));
    let ns0 = sh.stats.dsp_ns.load(Relaxed);
    std::thread::sleep(Duration::from_secs(seconds));
    let wall = t0.elapsed().as_secs_f64();
    let core = (cpu_seconds() - c0) / wall * 100.0;
    let frames = sh.stats.frames.load(Relaxed) - f0;
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;

    println!("status        {:?}", sh.status());
    println!("audio         {:.2} s in {wall:.2} s", frames as f64 / 100.0);
    println!("cpu           {core:.2} % of one thread, {:.3} % of the chip", core / cores);
    println!(
        "per frame     {:.0} us of the 10000 us available",
        (sh.stats.dsp_ns.load(Relaxed) - ns0) as f64 / 1000.0 / frames.max(1) as f64
    );
    println!("private RAM   {:.1} MB", private_mb());
    println!("delay         {:.0} ms", sh.stats.delay_us.load(Relaxed) as f64 / 1000.0);
    println!("underruns     {}", sh.stats.underruns.load(Relaxed));
    println!("skipped       {}", sh.stats.drops.load(Relaxed));

    sh.quit.store(true, Relaxed);
    sh.wake();
    let _ = thread.join();
}

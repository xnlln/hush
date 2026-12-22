//! Hush: removes background noise from your microphone, from the tray.

#![windows_subsystem = "windows"]

mod config;
mod devices;
mod dsp;
mod engine;
mod hiss;
mod selftest;
mod studio;
mod tray;

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub const WM_TRAY: u32 = WM_APP + 1;
/// The audio thread's status changed.
pub const WM_STATUS: u32 = WM_APP + 2;
/// Somebody started a second copy.
pub const WM_HELLO: u32 = WM_APP + 3;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--selftest") {
        selftest::run(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10));
        return;
    }
    if let Err(e) = tray::run() {
        tray::fatal(&e.to_string());
    }
}

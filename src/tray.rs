//! The tray icon and its menu, in plain Win32. The menu is built when opened,
//! so nothing has to be kept in memory or in sync while it's closed.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::eCapture;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::config::{self, Config};
use crate::devices::{self, Endpoint};
use crate::dsp::Mode;
use crate::engine::{self, Shared, Status};
use crate::studio::Style;
use crate::{WM_HELLO, WM_STATUS, WM_TRAY};

const CLASS: PCWSTR = w!("HushTrayWindow");
const CABLE_URL: PCWSTR = w!("https://vb-audio.com/Cable/");
const MIC_SETTINGS: PCWSTR = w!("ms-settings:privacy-microphone");

const ID_TOGGLE: usize = 1;
const ID_LIGHT: usize = 2;
const ID_NORMAL: usize = 3;
const ID_STRONG: usize = 4;
const ID_MONITOR: usize = 5;
const ID_AUTOSTART: usize = 6;
const ID_CABLE: usize = 7;
const ID_PRIVACY: usize = 8;
const ID_QUIT: usize = 9;
/// Plus the style's number.
const ID_STYLE: usize = 20;
const ID_STYLE_LAST: usize = ID_STYLE + 3;
const ID_MIC_DEFAULT: usize = 100;

struct App {
    shared: Arc<Shared>,
    config: Config,
    icons: [HICON; 3],
    taskbar_created: u32,
    told_about_cable: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Run `f` on the app. Must not be held across anything that pumps messages.
fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}

pub fn fatal(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("Hush"), MB_OK | MB_ICONERROR);
    }
}

pub fn run() -> Result<()> {
    unsafe {
        let _mutex = CreateMutexW(None, false, w!("Local\\HushSingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(other) = FindWindowW(CLASS, None) {
                let _ = PostMessageW(Some(other), WM_HELLO, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;

        let instance = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        });
        // Hidden top-level window: message-only ones don't get TaskbarCreated.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Hush"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;

        let config = Config::load();
        let shared = Shared::new(config.mode(), config.style, config.mic.clone(), false)?;
        shared.hwnd.store(hwnd.0 as isize, Relaxed);
        APP.set(Some(App {
            shared: shared.clone(),
            config,
            icons: [icon(0x2ecc71)?, icon(0x9aa0a6)?, icon(0xf39c12)?],
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            told_about_cable: false,
        }));
        add_icon(hwnd);

        let audio = std::thread::Builder::new()
            .name("audio".into())
            .stack_size(256 * 1024)
            .spawn({
                let shared = shared.clone();
                move || engine::run(shared)
            })
            .map_err(|_| windows::core::Error::from(E_OUTOFMEMORY))?;

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }

        shared.quit.store(true, Relaxed);
        shared.wake();
        let _ = audio.join();
    }
    Ok(())
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => match lp.0 as u32 {
            WM_LBUTTONUP => {
                command(hwnd, ID_TOGGLE, &[]);
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
            NIN_BALLOONUSERCLICK => {
                if with(|a| a.shared.status()) == Some(Status::NoCable) {
                    launch(CABLE_URL);
                }
            }
            _ => {}
        },
        WM_STATUS => {
            update_icon(hwnd);
            let nag = with(|a| {
                a.shared.status() == Status::NoCable && !std::mem::replace(&mut a.told_about_cable, true)
            });
            if nag == Some(true) {
                balloon(
                    hwnd,
                    "One more step: install VB-CABLE",
                    "Hush needs this free virtual cable to pass your cleaned voice to other apps. Click to open its website.",
                );
            }
        }
        WM_HELLO => balloon(hwnd, "Hush is already running", "Right-click this icon for the menu."),
        WM_DESTROY => unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
            PostQuitMessage(0);
        },
        _ => {
            // Explorer restarted and forgot every tray icon.
            if msg >= 0xC000 && with(|a| a.taskbar_created) == Some(msg) {
                add_icon(hwnd);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
    }
    LRESULT(0)
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn copy_text(dst: &mut [u16], text: &str) {
    let max = dst.len() - 1;
    for (d, s) in dst[..max].iter_mut().zip(text.encode_utf16()) {
        *d = s;
    }
}

fn status_text(a: &App) -> &'static str {
    match a.shared.status() {
        Status::Starting => "Starting…",
        Status::Active if a.shared.monitor.load(Relaxed) => "Playing your mic to you",
        Status::Active if a.config.enabled => "Cleaning your mic",
        Status::Active => "On a call, noise removal off",
        Status::Idle => "Ready (mic closed, no app is listening)",
        Status::NoCable => "VB-CABLE is not installed",
        Status::NoMic => "No microphone found",
        Status::MicBlocked => "Windows is blocking mic access",
        Status::Retrying => "Audio device problem, retrying…",
    }
}

fn state_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut d = icon_data(hwnd);
    d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    with(|a| {
        d.hIcon = match a.shared.status() {
            Status::Starting | Status::Active | Status::Idle => a.icons[!a.config.enabled as usize],
            _ => a.icons[2],
        };
        copy_text(&mut d.szTip, &format!("Hush: {}", status_text(a)));
    });
    d
}

fn add_icon(hwnd: HWND) {
    // At sign-in the taskbar may not be ready; TaskbarCreated covers that.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &state_data(hwnd));
    }
}

fn update_icon(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &state_data(hwnd));
    }
}

fn balloon(hwnd: HWND, title: &str, text: &str) {
    let mut d = icon_data(hwnd);
    d.uFlags = NIF_INFO;
    d.dwInfoFlags = NIIF_INFO;
    copy_text(&mut d.szInfoTitle, title);
    copy_text(&mut d.szInfo, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

fn launch(target: PCWSTR) {
    unsafe {
        ShellExecuteW(None, w!("open"), target, None, None, SW_SHOWNORMAL);
    }
}

fn show_menu(hwnd: HWND) {
    let mics: Vec<Endpoint> = devices::enumerator()
        .map(|en| devices::list(&en, eCapture))
        .unwrap_or_default()
        .into_iter()
        .filter(|e| !e.is_cable())
        .collect();
    let Some((status, text, config, monitor)) = with(|a| {
        (a.shared.status(), status_text(a), a.config.clone(), a.shared.monitor.load(Relaxed))
    }) else {
        return;
    };

    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |m: HMENU, id: usize, on: bool, label: &str| {
            let flags = MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(m, flags, id, &HSTRING::from(label.replace('&', "&&")));
        };
        let line = || {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        };

        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(text));
        match status {
            Status::NoCable => add(menu, ID_CABLE, false, "Get VB-CABLE (free)…"),
            Status::MicBlocked => add(menu, ID_PRIVACY, false, "Open microphone settings…"),
            _ => {}
        }
        line();
        add(menu, ID_TOGGLE, config.enabled, "Remove noise");
        if let Ok(sub) = CreatePopupMenu() {
            add(sub, ID_LIGHT, config.strength == Mode::Light, "Light: keeps some room sound");
            add(sub, ID_NORMAL, config.strength == Mode::Normal, "Normal");
            add(sub, ID_STRONG, config.strength == Mode::Strong, "Strong: also quiets the gaps between words");
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Strength"));
        }
        if let Ok(sub) = CreatePopupMenu() {
            let labels = [
                "Off",
                "Natural: even volume, a bit clearer",
                "Warm: podcast",
                "Radio: deep and punchy",
            ];
            for (style, label) in Style::ALL.into_iter().zip(labels) {
                add(sub, ID_STYLE + style as usize, config.style == style, label);
            }
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Studio sound"));
        }
        if let Ok(sub) = CreatePopupMenu() {
            let chosen = mics.iter().any(|m| m.id == config.mic);
            add(sub, ID_MIC_DEFAULT, !chosen, "Windows default");
            for (i, m) in mics.iter().enumerate() {
                add(sub, ID_MIC_DEFAULT + 1 + i, m.id == config.mic, &m.name);
            }
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Microphone"));
        }
        line();
        add(menu, ID_MONITOR, monitor, "Hear myself (use headphones)");
        add(menu, ID_AUTOSTART, config::autostart(), "Start with Windows");
        line();
        add(menu, ID_QUIT, false, "Quit");

        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Both calls are needed for the menu to close when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let id = TrackPopupMenu(menu, flags, p.x, p.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        command(hwnd, id.0 as usize, &mics);
    }
}

fn command(hwnd: HWND, id: usize, mics: &[Endpoint]) {
    match id {
        0 => return,
        ID_CABLE => return launch(CABLE_URL),
        ID_PRIVACY => return launch(MIC_SETTINGS),
        ID_QUIT => unsafe {
            let _ = DestroyWindow(hwnd);
            return;
        },
        ID_AUTOSTART => {
            if !config::set_autostart(!config::autostart()) {
                balloon(hwnd, "Couldn't change startup", "Windows refused the change.");
            }
            return;
        }
        _ => {}
    }
    let saved = with(|a| {
        let before = a.config.clone();
        match id {
            ID_TOGGLE => a.config.enabled = !a.config.enabled,
            ID_LIGHT => a.config.strength = Mode::Light,
            ID_NORMAL => a.config.strength = Mode::Normal,
            ID_STRONG => a.config.strength = Mode::Strong,
            ID_STYLE..=ID_STYLE_LAST => a.config.style = Style::from_u8((id - ID_STYLE) as u8),
            ID_MONITOR => {
                a.shared.monitor.fetch_xor(true, Relaxed);
                a.shared.wake();
            }
            ID_MIC_DEFAULT => a.config.mic.clear(),
            _ => {
                if let Some(m) = id.checked_sub(ID_MIC_DEFAULT + 1).and_then(|i| mics.get(i)) {
                    a.config.mic = m.id.clone();
                }
            }
        }
        if a.config == before {
            return true;
        }
        a.shared.mode.store(a.config.mode() as u8, Relaxed);
        a.shared.style.store(a.config.style as u8, Relaxed);
        if a.config.mic != before.mic {
            *a.shared.mic.lock().unwrap() = a.config.mic.clone();
            a.shared.wake();
        }
        a.config.save().is_ok()
    });
    update_icon(hwnd);
    if saved == Some(false) {
        balloon(hwnd, "Couldn't save settings", "Hush can't write hush.ini next to its exe. Settings last until you quit.");
    }
}

/// A 32x32 microphone, drawn here so no image files or decoders are needed.
fn icon(rgb: u32) -> Result<HICON> {
    const N: i32 = 32;
    // Distance from a vertical segment at x=16 (a capsule outline).
    let capsule = |x: f32, y: f32, y0: f32, y1: f32| ((x - 16.0).powi(2) + (y - y.clamp(y0, y1)).powi(2)).sqrt();
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);

    let mut img = Vec::with_capacity(40 + (N * N * 4 + N * 4) as usize);
    for v in [40u32, N as u32, N as u32 * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        img.extend(v.to_le_bytes()); // BITMAPINFOHEADER
    }
    for row in (0..N).rev() {
        for col in 0..N {
            let (x, y) = (col as f32 + 0.5, row as f32 + 0.5);
            let body = cover(capsule(x, y, 7.5, 14.5) - 6.0);
            let cup = if y > 14.0 { cover((capsule(x, y, 0.0, 14.5) - 9.5).abs() - 1.3) } else { 0.0 };
            let stem = cover((x - 16.0).abs() - 1.3) * cover((y - 27.0).abs() - 3.0);
            let foot = cover((x - 16.0).abs() - 6.0) * cover((y - 29.7).abs() - 1.3);
            let a = body.max(cup).max(stem).max(foot);
            img.extend((rgb | ((a * 255.0) as u32) << 24).to_le_bytes());
        }
    }
    img.resize(img.len() + (N * N / 8) as usize, 0); // unused 1-bit mask
    unsafe { CreateIconFromResourceEx(&img, true, 0x0003_0000, N, N, LR_DEFAULTCOLOR) }
}

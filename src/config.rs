//! Settings in `hush.ini` next to the exe, and the "start with Windows" entry.

use std::path::PathBuf;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::dsp::Mode;
use crate::studio::Style;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Config {
    pub enabled: bool,
    /// Never `Off`; that's what `enabled` is for.
    pub strength: Mode,
    pub style: Style,
    /// Endpoint id; empty means the Windows default.
    pub mic: String,
}

impl Default for Config {
    fn default() -> Self {
        Self { enabled: true, strength: Mode::Normal, style: Style::Off, mic: String::new() }
    }
}

fn path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("hush.ini"))
}

impl Config {
    pub fn load() -> Self {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        path().map_or(Ok(()), |p| std::fs::write(p, self.render()))
    }

    pub fn mode(&self) -> Mode {
        if self.enabled { self.strength } else { Mode::Off }
    }

    fn parse(text: &str) -> Self {
        let mut c = Self::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            match (k.trim(), v.trim()) {
                ("enabled", v) => c.enabled = v != "0",
                ("strength", "light") => c.strength = Mode::Light,
                ("strength", "strong") => c.strength = Mode::Strong,
                ("studio", "natural") => c.style = Style::Natural,
                ("studio", "warm") => c.style = Style::Warm,
                ("studio", "radio") => c.style = Style::Radio,
                ("mic", v) => c.mic = v.to_string(),
                _ => {}
            }
        }
        c
    }

    fn render(&self) -> String {
        let strength = match self.strength {
            Mode::Light => "light",
            Mode::Strong => "strong",
            _ => "normal",
        };
        let studio = match self.style {
            Style::Off => "off",
            Style::Natural => "natural",
            Style::Warm => "warm",
            Style::Radio => "radio",
        };
        format!(
            "enabled={}\nstrength={strength}\nstudio={studio}\nmic={}\n",
            self.enabled as u8, self.mic
        )
    }
}

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_NAME: PCWSTR = w!("Hush");

fn run_command() -> Option<String> {
    Some(format!("\"{}\"", std::env::current_exe().ok()?.display()))
}

/// True only if the entry points at this copy of the exe.
pub fn autostart() -> bool {
    let mut buf = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    let len = (bytes as usize / 2).saturating_sub(1).min(buf.len());
    r == ERROR_SUCCESS && Some(String::from_utf16_lossy(&buf[..len])) == run_command()
}

pub fn set_autostart(on: bool) -> bool {
    let r = unsafe {
        if on {
            let Some(cmd) = run_command() else { return false };
            let cmd = HSTRING::from(cmd);
            let bytes = (cmd.len() as u32 + 1) * 2;
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_NAME,
                REG_SZ.0,
                Some(cmd.as_ptr().cast()),
                bytes,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME)
        }
    };
    r == ERROR_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for style in Style::ALL {
            let mic = "{0.0.1}.{ab=c}".into();
            let c = Config { enabled: false, strength: Mode::Strong, style, mic };
            assert_eq!(Config::parse(&c.render()), c);
        }
    }

    #[test]
    fn survives_garbage() {
        assert_eq!(Config::parse("strength=banana\n\u{0}\nx"), Config::default());
    }
}

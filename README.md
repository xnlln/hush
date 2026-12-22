# Hush

A tiny background noise remover for your microphone on Windows 10/11. It lives in the tray and has no window.

```
your mic -> Hush -> CABLE Input  =>  CABLE Output -> Discord, games, OBS...
```

## Setup

1. Install [VB-CABLE](https://vb-audio.com/Cable/) (free) and restart.
2. Installing it can make the cable your default **playback** device, which silences your headphones and sends PC sound into your mic. In Windows *Settings > System > Sound > Output*, pick your headphones or speakers again.
3. Run `hush.exe`.
4. In each app, choose **CABLE Output** as the microphone. Turn off the app's own noise suppression.

## Using it

- **Left-click** the icon: noise removal on (green) or off (gray). Off passes your voice through unchanged, so calls carry on.
- **Right-click**: strength, microphone, *Hear myself*, *Start with Windows*, quit.
- **Orange icon**: something needs attention; hover to see what.

| Strength | What it does |
|---|---|
| Light | Lowers noise by about 12 dB and keeps some room sound |
| Normal | Removes as much noise as it can |
| Strong | Also quiets the gaps between words, such as typing while you listen |

Settings are saved in `hush.ini` next to the exe. After moving the exe, turn *Start with Windows* on again.

## Cost

Measured on a Ryzen 5 5625U, release build:

| | CPU (whole chip) | Private RAM |
|---|---|---|
| Nobody listening (mic closed) | about 0.01 % | 2.1 MB |
| On a call | about 0.1 % | 2.5 MB |

Mic-to-output delay is about 43 ms, plus whatever VB-CABLE and the calling app add. Run `hush --selftest 20 | more` to measure your own PC; it uses the mic but plays only silence and saves nothing.

## Limits

- Noise goes down most in pauses. Sound that overlaps your voice is only partly removed.
- Typing between words needs *Strong*.
- Other people talking nearby are voices too, so they are not removed.

## How it works

- `hiss.rs` learns the steady background level and subtracts it. RNNoise tends to mistake hiss for speech, so this runs first.
- `dsp.rs` runs [RNNoise](https://github.com/jneem/nnnoiseless), applies the strength, and corrects for the mic and cable clocks drifting apart.
- `engine.rs` is the audio thread. It opens the mic only while a program is recording from the cable.
- `devices.rs` finds microphones, the cable, and who is listening.
- `tray.rs` and `config.rs` are the icon, menu and settings.

## Build and test

```powershell
cargo build --release
cargo test
```

Tests that need hardware are skipped by default:

```powershell
cargo test listener -- --ignored --nocapture
cargo test cable_end -- --ignored --nocapture
```

The second needs VB-CABLE, a running Hush, and no other app using the cable.

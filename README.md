<p align="center"><img src="assets/logo.svg" width="160" alt="Hush logo"></p>

<h1 align="center">Hush</h1>

A tiny background noise remover for your microphone on Windows 10/11. It lives in the tray, has no window, and runs entirely on your PC.

![A voice recording before and after Hush: the noise between the words is gone](assets/before-after.png)

```
your mic -> Hush -> CABLE Input  =>  CABLE Output -> Discord, games, OBS...
```

## Setup

1. Download the zip from [Releases](https://github.com/xnlln/hush/releases) and unpack it to a folder you'll keep, such as `Documents\Hush`.
2. Install [VB-CABLE](https://vb-audio.com/Cable/) (free) and restart.
3. Installing it can make the cable your default **playback** device, which silences your headphones and sends PC sound into your mic. In Windows *Settings > System > Sound > Output*, pick your headphones or speakers again.
4. Run `hush.exe`. Windows may warn about an unknown publisher because the app isn't signed: choose *More info*, then *Run anyway*.
5. In each app, choose **CABLE Output** as the microphone. Turn off the app's own noise suppression.

## Using it

- **Left-click** the icon: noise removal on (green) or off (gray). Off passes your voice through unchanged, so calls carry on.
- **Right-click**: strength, studio sound, microphone, *Hear myself*, *Start with Windows*, quit.
- **Orange icon**: something needs attention; hover to see what.

| Strength | What it does |
|---|---|
| Light | Lowers noise by about 12 dB and keeps some room sound |
| Normal | Removes as much noise as it can (33 dB in the picture above) |
| Strong | Also quiets the gaps between words, such as typing while you listen |

| Studio sound | What it does |
|---|---|
| Off | Leaves your voice as it is |
| Natural | Even volume and a bit more clarity |
| Warm | Podcast: fuller lows, less boxiness, clearer |
| Radio | Deep, bright and dense, for a radio host sound |

All three presets even out your volume, soften harsh "s" sounds and stop you from clipping. They add no delay. In a new setup, give the volume a few seconds of talking to settle.

Settings are saved in `hush.ini` next to the exe. After moving the exe, turn *Start with Windows* on again.

## Cost

Measured on a Ryzen 5 5625U, release build:

| | CPU (whole chip) | Private RAM |
|---|---|---|
| Nobody listening (mic closed) | about 0.01 % | 2.1 MB |
| On a call | about 0.1 to 0.25 % | 2.5 MB |

Mic-to-output delay is about 43 ms, plus whatever VB-CABLE and the calling app add. Run `hush --selftest 20 | more` to measure your own PC; it uses the mic but plays only silence and saves nothing.

## Limits

- Noise goes down most in pauses. Sound that overlaps your voice is only partly removed.
- Typing between words needs *Strong*.
- Other people talking nearby are voices too, so they are not removed.

## About the picture

It shows a computer voice mixed with artificial fan noise, hum and hiss, run through Hush's own code on *Normal*. In the pauses, noise dropped by 12 dB on Light, 33 dB on Normal and 44 dB on Strong. Real rooms vary.

## How it works

- `hiss.rs` learns the steady background level and subtracts it. RNNoise tends to mistake hiss for speech, so this runs first.
- `dsp.rs` runs [RNNoise](https://github.com/jneem/nnnoiseless), applies the strength, and corrects for the mic and cable clocks drifting apart.
- `studio.rs` is the studio sound: rumble filter, auto level, EQ, de-esser, compressor and limiter.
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

The second needs VB-CABLE and a running Hush. It checks the mic opening and closing only if no other app is using the cable.

`tools\package.ps1` makes the release zip.

## License

[MIT](LICENSE). The libraries inside the exe are listed in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt). VB-CABLE is a separate product by VB-Audio and is not included.

# HyperX EQ (`hyperx-eq`)

Lightweight, native Rust replacement for **HyperX NGENUITY** targeting the **HyperX Cloud Alpha 2 Wireless** headset on Windows.

## Why?

HyperX NGENUITY's default software EQ runs a 4-process stack (.NET Avalonia UI, ZeroMQ/FlatBuffers IPC, JUCE + ONNX Runtime `SONAMIGaming_x64.dll`, and a Virtual Audio Cable kernel driver `vachpxkd.sys`). Under heavy PC CPU load, that userspace loopback audio pipeline can starve, glitch, or reset.

**`hyperx-eq` eliminates the entire software audio pipeline.** It speaks HyperX's Universal USB HID protocol (`VID_03F0&PID_08BE`, UsagePage `0xFF13`) directly to program your 10-band equalizer (`32..16000 Hz`, `0.1 dB` precision, `±8 dB`) into the headset's **onboard Airoha hardware DSP**:

- **0.00% PC CPU during audio playback** — DSP runs inside the headset itself.
- **0 ms added latency** — audio goes straight over Windows' native `usbaudio.sys` driver (`Headphones (HyperX Cloud Alpha 2 Wireless Game)`), no virtual audio cable required.
- **Immune to 100% PC CPU load** — impossible to stutter, crackle, or fail under heavy load.
- **On-Demand Animated Studio UI (`eframe`/`egui`)** — **Equalizer**: one frequency curve you edit directly (drag a point, scroll ±0.5 dB, `Shift+Scroll` ±0.1 dB, arrow keys, double-click to reset), presets with curve thumbnails, undo/redo (`Ctrl+Z` / `Ctrl+Y`), and 1-click hardware bypass. **Lights**: click the knob or a button on the live station preview to change its color and effect. **Headset**: battery, volume, game/chat balance, notification sounds, Windows startup, and NGENUITY import. Closing the window releases 100% of GPU/VRAM while the tray daemon stays at 0% CPU.

## Quick Install (Windows)

```powershell
.\scripts\install.ps1
```

This builds the release binary, installs it to `%LOCALAPPDATA%\hyperx-eq\hyperx-eq.exe`, creates a **HyperX EQ** Start Menu shortcut, enables Windows login auto-start (`HKCU\...\Run\HyperXEQ`), and starts the tray app. Pass `-PresetName "<name>"` to optionally import an existing preset from NGENUITY if no config exists yet.

To uninstall:

```powershell
.\scripts\uninstall.ps1
```

## Configuration

Settings live in `%APPDATA%\hyperx-eq\config.toml` (auto-created with the `"Flat"` preset on first run):

```toml
preset_name = "Alpha 2 Clean V"
onboard_slot = 1
with_depop = true
gains_db = [7.5, 5.8, 2.8, 0.2, 0.4, 1.2, 2.8, 5.0, 5.2, 6.8]
```

Bands correspond to `[32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000]` Hz. The app reads back the headset's onboard EQ before writing so flash is only written when values differ, and preserves existing headset volume, mute, sidetone, and chat mix settings when activating the target slot.

## CLI Commands

```powershell
$app = "$env:LOCALAPPDATA\hyperx-eq\hyperx-eq.exe"

& $app                                      # Start tray daemon and open Equalizer Studio UI
& $app --background                         # Start silently in system tray (used on Windows login)
& $app --ui                                 # Open Equalizer Studio UI window
& $app --status                             # Show firmware, RF link, battery, and active DSP bands
& $app --apply                              # Detect headset and apply EQ once (idempotent)
& $app --force-apply                        # Rewrite onboard EQ slot even if bands already match
& $app --enable / --disable                 # Toggle hardware EQ active vs flat 0.0 dB bypass
& $app --prompt-mode tone | voice           # Switch headset prompt sound mode
& $app --lights on | off                    # Enable or fully disable all base station lights
& $app --import-ngenuity "<Preset Name>"    # Import a 10-band preset from NGENUITY preferences.json
& $app --install-startup                    # Enable Windows login auto-start (--background)
& $app --uninstall-startup                  # Disable Windows login auto-start
```

## Requirements

- Windows 10 / 11 (x64)
- HyperX Cloud Alpha 2 Wireless with base station MCU firmware `>= 24870` (`0x6126`)
- Rust toolchain (`x86_64-pc-windows-msvc`) to build from source

## Verification

```powershell
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

## Disclaimer

This is an unofficial, independent open-source project and is not affiliated with, endorsed by, or supported by HyperX or HP Inc. **HyperX**, **Cloud Alpha**, and **NGENUITY** are trademarks of HP Inc.

This software communicates directly with your headset's USB HID interface and writes equalizer and lighting settings to onboard hardware memory. It is provided "as is", without warranty of any kind — use at your own risk.

## License

Licensed under the [MIT License](LICENSE).

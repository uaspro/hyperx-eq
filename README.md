<p align="center">
  <img src="assets/readme/hero.svg" width="100%" alt="HyperX EQ: the lag-free, lightweight NGENUITY replacement for HyperX Cloud Alpha 2 Wireless">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0B0B0F?style=for-the-badge&logo=windows&logoColor=white" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/Rust-native-0B0B0F?style=for-the-badge&logo=rust&logoColor=FF8A54" alt="Native Rust">
  <a href="https://github.com/uaspro/hyperx-eq/releases/latest"><img src="https://img.shields.io/github/v/release/uaspro/hyperx-eq?style=for-the-badge&color=FF2E4D&label=download" alt="Download latest release"></a>
  <img src="https://img.shields.io/badge/license-MIT-0B0B0F?style=for-the-badge" alt="MIT license">
</p>

<h3 align="center">Your EQ runs inside the headset, not on your PC.</h3>
<p align="center">
  A small, open-source replacement for HyperX NGENUITY on the <b>Cloud Alpha 2 Wireless</b>.<br>
  No virtual audio driver, no stack of background processes, and no crackling when your CPU is maxed out.
</p>

<p align="center">
  <img src="assets/readme/tour.webp" width="100%" alt="App tour: equalizer with Prevent clipping and preset import and export, EQ slots with per-game apps, headset battery, volume, game/chat balance and microphone, station lights, key actions, and Stealth alerts">
</p>

## Why switch?

<table>
<tr>
<td width="50%" valign="top">

### 🎧 No lag, no crackle
Your EQ is saved to the headset's own DSP chip, and sound goes straight through the standard Windows USB audio driver. You get **0 ms added latency** and **0% CPU** while listening, and a fully loaded PC can't make the audio stutter. **Prevent clipping** lowers boosted curves so loud sounds don't distort.

</td>
<td width="50%" valign="top">

### 🎚️ Easy to use
Drag a point on the curve, scroll to fine-tune, undo and redo, or pick a built-in preset. Share a preset as a small file, or import an AutoEQ GraphicEQ file made for your headphones. Keep three sounds in the headset's EQ slots and switch between them with the wheel on the base station, or let a game switch to its own slot while it's in front. Works with screen readers such as Narrator and NVDA.

</td>
</tr>
<tr>
<td valign="top">

### 💡 Your station, your way
Pick a color and effect for the volume ring and each of the six keys. **Stealth** keeps the station dark until something needs you: a muted mic, low battery, a dropped headset, or a volume change. If every alert is off, your first switch to Stealth turns these on. The mic-mute light finds the key that mutes your mic, even after you remap the keys. **Off** keeps it fully dark. Press ▶ next to any alert to try it on the station.

</td>
<td valign="top">

### ⌨️ Keys that do what you want
Give each station key its own tap, double-tap, and hold action: mic, game/chat mix, sound, media, or a keyboard key. Pick it from a grid of icons. It's saved in the base station, so it works even when the app is closed.

</td>
</tr>
<tr>
<td valign="top">

### 🎙️ Everything at a glance
Set the volume and game/chat balance, see the battery and about how long it will last, plus microphone mute, gain, and sidetone, all on one page. It also checks that Windows plays sound on the headset's Game device and sends calls to its Chat device, which the balance needs. The tray icon shows the charge, and a Windows notification tells you once when it runs low. Optional PC shortcuts switch EQ slots, the mix, or your mic from anywhere.

</td>
<td valign="top">

### 🪶 Featherweight
One ~5 MB executable. It sits in the tray at 0% CPU, and closing the window frees all its GPU memory. Nothing else to install: no services, no drivers, no .NET runtime.

</td>
</tr>
<tr>
<td valign="top">

### 🛡️ Built to be reliable
Reconnects on its own and keeps running at full speed when the PC is busy. Edits made while the headset sleeps are applied when it wakes up, and it only writes to the headset's memory when something actually changed: once you let go of a point, or once you stop scrolling. If the base station ever stops responding after the PC sleeps, restart it from **Settings > Troubleshooting** instead of replugging it. The same section can write the EQ again and open the log file.

</td>
<td valign="top">

### 🔒 Private and open
No account, no internet access, no telemetry. To check for updates, **Release notes** in **Settings** opens the releases page in your browser. MIT licensed, and you can bring your NGENUITY presets with you: pick one from the list in **Settings**.

</td>
</tr>
</table>

## How it works

<p align="center">
  <img src="assets/readme/how-it-works.svg" width="100%" alt="NGENUITY routes audio through a virtual audio driver and EQ software on your CPU. HyperX EQ sends audio straight to the headset, which runs the EQ on its own chip.">
</p>

HyperX EQ programs the headset once over USB, then gets out of the way. Your PC just plays audio, and the headset does the rest.

## Install

1. Download **`HyperX-EQ-Setup.exe`** from the [**Latest Release**](https://github.com/uaspro/hyperx-eq/releases/latest) (built directly by GitHub Actions, with SHA-256 checksum) and run it. It doesn't need admin rights.
2. Click **Install**. The app opens when it is done and starts with Windows unless you untick that.

The installer is not code-signed, so Windows SmartScreen may warn about an unknown publisher: choose **More info**, then **Run anyway**. To update, run a newer installer; to remove the app, use **Settings > Apps**. Your settings are kept either way.

Prefer no installer? `hyperx-eq.exe` from the same page is the portable version. Put it in a permanent folder before you turn on **Start with Windows** in **Settings**.

<details>
<summary><b>Build and install from source</b></summary>

Requires the [Rust toolchain](https://rustup.rs):

```powershell
git clone https://github.com/uaspro/hyperx-eq
cd hyperx-eq
.\scripts\install.ps1
```

This compiles the app, adds **HyperX EQ** to the Start Menu, enables Windows startup, and launches it in the tray. Add `-PresetName "<name>"` to import an NGENUITY preset on first install. To uninstall, run `.\scripts\uninstall.ps1` (add `-RemoveConfig` to delete your settings too).

</details>

## Requirements

- HyperX **Cloud Alpha 2 Wireless** with base station firmware `24870` or newer (the app shows yours under **Settings**)
- Windows 10 or 11 (x64)

<details>
<summary><b>Command line</b></summary>

```powershell
$app = "$env:LOCALAPPDATA\hyperx-eq\hyperx-eq.exe"

& $app                                      # Start the tray app and open the window
& $app --background                         # Start silently in the tray (used at Windows login)
& $app --ui                                 # Open the window
& $app --status                             # Firmware, wireless link, battery, and active EQ bands
& $app --apply                              # Apply the EQ once (skips the write if already applied)
& $app --force-apply                        # Rewrite the EQ even if it already matches
& $app --enable / --disable                 # Turn the EQ on, or bypass it (flat 0 dB)
& $app --slot 1 | 2 | 3                     # Switch the active EQ slot
& $app --restore-backup                     # Put back the EQ slots the headset had before this app
& $app --lights on | stealth | off          # Station lights on, dark until an alert, or fully off
& $app --restart-station                    # Restart an unresponsive base station (run as admin)
& $app --prompt-mode tone | voice           # Headset notifications: beeps or spoken messages
& $app --import-ngenuity "<Preset Name>"    # Import a 10-band preset from NGENUITY
& $app --install-startup                    # Start with Windows
& $app --uninstall-startup                  # Don't start with Windows
& $app --quit                               # Close the running tray app
& $app --version                            # Show the app version
```

While the tray app is running, headset commands go through it, and `--status` shows what it last read from the headset. Without it, they talk to the headset directly. A command that fails prints why and exits with a non-zero code. Like the app, the first `--lights stealth` turns on the recommended alerts if every alert is off.

</details>

<details>
<summary><b>Configuration file</b></summary>

Settings are saved to `%APPDATA%\hyperx-eq\config.toml`, which is created with the `Flat` preset on first run. The app keeps it up to date, so you rarely need to edit it.

```toml
preset_name = "Alpha 2 Clean V"
onboard_slot = 1
gains_db = [7.5, 5.8, 2.8, 0.2, 0.4, 1.2, 2.8, 5.0, 5.2, 6.8]   # 32 Hz to 16 kHz, ±8 dB
prevent_clipping = true      # lower what is written so the loudest band sits at 0 dB
lock_active_profile = false  # true turns the station wheel back to this slot
low_battery_notification = true  # false skips the Windows notification when the battery runs low

[lighting]
all_lights_enabled = true    # false turns off every light on the base station
stealth_mode = false         # true keeps the station dark until an alert lights it
volume_display = false       # true still shows volume changes on the ring for 2 s while dark

[lighting.indicators]
mic_mute = true              # a station key turns red while the mic is muted
mic_mute_key = 0             # 0 picks the key that mutes the mic; 1 to 6 fixes the key

[auto_slots]
enabled = false              # true switches to an app's slot while that app is in front

[[auto_slots.rules]]
exe = "game.exe"
slot = 2
```

The ten bands are `32, 64, 125, 250, 500, 1k, 2k, 4k, 8k, 16k` Hz, adjustable in 0.1 dB steps. When the app switches the active EQ slot, it keeps your volume, mute, sidetone, and game/chat mix as they were. A config file from version 1.1.0 or older has no `prevent_clipping` line and loads with it off, so your sound stays as loud as before until you turn it on. It keeps its alerts as they were, its `mic_mute_key = 4` (that version's default, which is Playback mute on a factory station) counts as `0` unless Key 4 has a mic action, a preset named `Harman Reference` is now called `Balanced`, and per-game slots stay off. `lock_active_profile` can only be set here.

</details>

<details>
<summary><b>Build and test</b></summary>

```powershell
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

`rust-toolchain.toml` pins the Rust version that CI and releases use; rustup installs it on the first build.

The app talks to the headset over HyperX's USB HID protocol (`VID_03F0&PID_08BE`, usage page `0xFF13`) and writes the EQ to the headset's onboard Airoha DSP.

</details>

## Disclaimer

This is an unofficial, independent project. It is not affiliated with, endorsed by, or supported by HyperX or HP Inc. **HyperX**, **Cloud Alpha**, and **NGENUITY** are trademarks of HP Inc.

The app writes equalizer, lighting, and key settings to the onboard memory of your headset and base station over USB. It is provided "as is", without warranty of any kind. Use it at your own risk.

## License

[MIT](LICENSE)

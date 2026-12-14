#![windows_subsystem = "windows"]

mod buttons;
mod config;
mod engine;
mod hid;
mod indicators;
mod ipc;
mod log;
mod profiles;
mod protocol;
mod shortcuts;
mod startup;
mod station;
mod tray;
mod ui;

use config::{Config, import_preset_from_ngenuity, ngenuity_preferences_path};
use engine::{apply_preset, apply_station_lighting, inspect_headset, select_onboard_slot};
use hid::HidDevice;
use ipc::{IpcRequest, IpcResponse, send_request};
use protocol::{
    ONBOARD_EQ_FREQUENCIES, ONBOARD_EQ_SLOT_COUNT, PromptSoundMode, format_chat_mix_raw,
    playback_volume_raw_to_percent,
};
use startup::{
    acquire_single_instance, harden_process_priority, install_startup, is_startup_enabled,
    uninstall_startup,
};

use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

fn main() -> ExitCode {
    harden_process_priority();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(|s| s.as_str());

    let is_gui_launch = matches!(first, None | Some("--background") | Some("--tray") | Some("--ui"));
    if !is_gui_launch {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    log::init(!is_gui_launch || matches!(first, Some("--console")));

    match first {
        // Default launch (e.g. Start Menu): start daemon + open Studio UI (or focus existing UI)
        None => run_daemon_mode(true),
        // Silent Windows login startup mode: stay in tray only (0 VRAM, 0% CPU)
        Some("--background") | Some("--tray") => run_daemon_mode(false),
        // Console debug tray mode
        Some("--console") => run_daemon_mode(false),
        // On-demand GPU Studio UI window
        Some("--ui") => run_ui_mode(),
        Some("--version") | Some("-V") | Some("version") => {
            println!("hyperx-eq {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help") | Some("-h") | Some("help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("--status") | Some("status") => cmd_status(),
        Some("--apply") | Some("apply") => cmd_apply(false),
        Some("--force-apply") | Some("force-apply") => cmd_apply(true),
        Some("--enable") | Some("enable") => cmd_set_enabled(true),
        Some("--disable") | Some("disable") => cmd_set_enabled(false),
        Some("--slot") | Some("slot") => {
            let slot = args.get(1).and_then(|s| s.parse::<u8>().ok());
            match slot {
                Some(s) if (1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&s) => cmd_select_slot(s),
                _ => {
                    eprintln!("Usage: hyperx-eq --slot <1|2|3>");
                    ExitCode::FAILURE
                }
            }
        }
        Some("--restore-backup") | Some("restore-backup") => cmd_restore_backup(),
        Some("--prompt-mode") | Some("prompt-mode") => {
            let mode = match args.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("voice") => PromptSoundMode::Voice,
                Some("tone") | Some("beep") => PromptSoundMode::Tone,
                _ => {
                    eprintln!("Usage: hyperx-eq --prompt-mode <tone|voice>");
                    return ExitCode::FAILURE;
                }
            };
            cmd_set_prompt_mode(mode)
        }
        Some("--lights") | Some("lights") => {
            let mode = match args.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("on") => config::StationLightingMode::Normal,
                Some("off") => config::StationLightingMode::Off,
                Some("stealth") => config::StationLightingMode::Stealth,
                _ => {
                    eprintln!("Usage: hyperx-eq --lights <on|off|stealth>");
                    return ExitCode::FAILURE;
                }
            };
            cmd_set_lights(mode)
        }
        Some("--restart-station") | Some("restart-station") => {
            cmd_restart_station(args.get(1).is_some_and(|a| a == "--dry-run"))
        }
        Some("--install-startup") | Some("install-startup") => cmd_install_startup(),
        Some("--uninstall-startup") | Some("uninstall-startup") => cmd_uninstall_startup(),
        Some("--import-ngenuity") | Some("import-ngenuity") => {
            let Some(preset) = args.get(1).map(|s| s.as_str()) else {
                eprintln!("Usage: hyperx-eq --import-ngenuity <preset-name>");
                return ExitCode::FAILURE;
            };
            cmd_import_ngenuity(preset)
        }
        Some(other) => {
            eprintln!("Unknown argument: {other}\n");
            print_help();
            ExitCode::FAILURE
        }
    }
}

fn run_daemon_mode(open_ui_on_start: bool) -> ExitCode {
    let _guard = match acquire_single_instance() {
        Ok(Some(g)) => g,
        Ok(None) => {
            // Another daemon instance is already running. If user clicked Start Menu, open its UI!
            if open_ui_on_start {
                let _ = send_request(&IpcRequest::ShowUi, 1000);
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            log_error!("Single-instance check failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    let cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            log_error!("Failed to load config: {e}");
            Config::default()
        }
    };

    match tray::run_tray_app(cfg, open_ui_on_start) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log_error!("Tray daemon terminated with error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_ui_mode() -> ExitCode {
    // Ensure background daemon is running so the UI has a live IPC backend
    if send_request(&IpcRequest::GetState, 200).is_err()
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = Command::new(exe).arg("--background").spawn();
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(80));
            if send_request(&IpcRequest::GetState, 200).is_ok() {
                break;
            }
        }
    }

    match ui::run_ui_window() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log_error!("UI error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_set_enabled(enabled: bool) -> ExitCode {
    let mut cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    cfg.enabled = enabled;
    if let Err(e) = cfg.save() {
        eprintln!("Failed to save config: {e}");
        return ExitCode::FAILURE;
    }

    // Prefer updating via running daemon so there is no HID handle contention
    if send_request(
        &IpcRequest::UpdateConfig {
            config: Box::new(cfg.clone()),
            force: false,
        },
        1500,
    )
    .is_ok()
    {
        println!(
            "EQ {} (synced via background daemon).",
            if enabled { "enabled" } else { "disabled (flat bypass)" }
        );
        return ExitCode::SUCCESS;
    }

    cmd_apply(false)
}

fn cmd_set_prompt_mode(mode: PromptSoundMode) -> ExitCode {
    let mut cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    cfg.prompt_mode = mode;
    if let Err(e) = cfg.save() {
        eprintln!("Failed to save config: {e}");
        return ExitCode::FAILURE;
    }
    if send_request(
        &IpcRequest::UpdateConfig {
            config: Box::new(cfg.clone()),
            force: false,
        },
        1500,
    )
    .is_ok()
    {
        println!("Notification mode set to {:?} (synced via daemon).", mode);
        return ExitCode::SUCCESS;
    }
    cmd_apply(false)
}

fn cmd_set_lights(mode: config::StationLightingMode) -> ExitCode {
    let mut cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let desc = match mode {
        config::StationLightingMode::Normal => {
            cfg.lighting.set_normal_mode();
            "enabled"
        }
        config::StationLightingMode::Off => {
            cfg.lighting.set_all_off_mode();
            "fully disabled"
        }
        config::StationLightingMode::Stealth => {
            cfg.lighting.set_stealth_mode();
            "set to Stealth mode"
        }
    };
    if let Err(e) = cfg.save() {
        eprintln!("Failed to save config: {e}");
        return ExitCode::FAILURE;
    }
    if send_request(
        &IpcRequest::UpdateConfig {
            config: Box::new(cfg.clone()),
            force: false,
        },
        1500,
    )
    .is_ok()
    {
        println!("Station lights {desc} (synced via daemon).");
        return ExitCode::SUCCESS;
    }
    match HidDevice::open_alpha2() {
        Ok(mut dev) => match apply_station_lighting(&mut dev, &cfg.lighting) {
            Ok(()) => {
                println!("Station lights {desc}.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Failed to apply station lighting: {e}");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_status() -> ExitCode {
    let cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };

    println!("Config:           {}", Config::config_path().display());
    println!(
        "EQ Enabled:       {}",
        if cfg.enabled { "yes" } else { "no (flat hardware bypass)" }
    );
    println!(
        "Preset:           {} (slot {}, {})",
        cfg.slot_name(cfg.onboard_slot),
        cfg.onboard_slot,
        if cfg.lock_active_profile {
            "locked"
        } else {
            "follow station"
        }
    );
    println!(
        "Windows startup:  {}",
        if is_startup_enabled() { "enabled" } else { "disabled" }
    );

    let mut dev = match HidDevice::open_alpha2() {
        Ok(d) => d,
        Err(e) => {
            println!("Headset:          {e}");
            return ExitCode::FAILURE;
        }
    };

    match inspect_headset(&mut dev, cfg.onboard_slot) {
        Ok(snap) => {
            println!("Serial:           {}", snap.info.serial);
            println!("MCU Firmware:     {} (0x{:04X})", snap.info.mcu_fw, snap.info.mcu_fw);
            println!("Headset Firmware: 0x{:04X}", snap.info.headset_fw);
            println!(
                "Wireless RF:      {}",
                if snap.rf_connected { "connected" } else { "sleeping / disconnected" }
            );
            if let Some(bat) = snap.battery {
                println!(
                    "Battery:          {}%{}",
                    bat.percent,
                    if bat.charging { " (charging)" } else { "" }
                );
            }
            if let Some(ref audio) = snap.audio_settings {
                println!(
                    "Volume:           {}%{}",
                    playback_volume_raw_to_percent(audio.playback_level),
                    if audio.playback_unmuted { "" } else { " (muted)" }
                );
                if let Some(mix) = format_chat_mix_raw(audio.chat_mix_level) {
                    println!("Game/Chat Mix:    {mix}");
                }
                println!(
                    "Active HW EQ:     Slot {} / {} ({} bands)",
                    audio.playback_eq_index,
                    audio.playback_total_onboard_eq,
                    audio.playback_total_bands
                );
            }
            if let Some(pm) = snap.prompt_mode {
                println!("Prompt Mode:      {:?}", pm);
            }
            if let Some(br) = snap.led_brightness {
                println!("Station LEDs:     {}% brightness", br);
            }
            if let Ok(fp) = profiles::device_fingerprint(&snap.info.serial)
                && let Ok(Some(backup)) = profiles::load_backup_for_fingerprint(
                    &Config::backup_dir(),
                    &fp,
                    ONBOARD_EQ_SLOT_COUNT as u8,
                )
            {
                println!(
                    "Onboard Backup:   saved ({} slots, tag {})",
                    backup.slot_count,
                    profiles::device_tag(&backup.device_fingerprint)
                );
            }
            let active_idx = snap
                .audio_settings
                .as_ref()
                .map(|a| a.playback_eq_index)
                .unwrap_or(cfg.onboard_slot);
            for (i, maybe_slot) in snap.all_slots.iter().enumerate() {
                let idx = i as u8 + 1;
                let marker = if idx == active_idx { " [active]" } else { "" };
                let label = cfg.slot_name(idx);
                if let Some(slot) = maybe_slot {
                    let summary: Vec<String> = slot
                        .bands
                        .iter()
                        .enumerate()
                        .map(|(b_i, b)| format!("{}Hz:{:+.1}", ONBOARD_EQ_FREQUENCIES[b_i], b.gain_db()))
                        .collect();
                    println!("Slot {idx} ({label}){marker}: {}", summary.join("  "));
                } else {
                    println!("Slot {idx} ({label}){marker}: unavailable");
                }
            }
            if let Some(slot) = snap.active_slot {
                println!("Active slot {} bands:", slot.eq_index);
                for (i, band) in slot.bands.iter().enumerate() {
                    println!(
                        "  Band {:2}: {:5} Hz -> {:+5.1} dB (filter 0x{:02X})",
                        i + 1,
                        band.frequency_hz,
                        band.gain_db(),
                        band.filter_type
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Headset inspection failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_apply(force_write: bool) -> ExitCode {
    let cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut dev = match HidDevice::open_alpha2() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    let _ = apply_station_lighting(&mut dev, &cfg.lighting);
    match apply_preset(&mut dev, &cfg, force_write) {
        Ok(outcome) => {
            if !outcome.snapshot.rf_connected {
                println!(
                    "Base station detected ({}), but headset is sleeping/off.",
                    outcome.snapshot.info.serial
                );
                return ExitCode::SUCCESS;
            }
            println!(
                "Preset `{}` (enabled={}) active on onboard slot {} (bands_written={}, slot_switched={}, prompt_updated={})",
                cfg.preset_name,
                cfg.enabled,
                cfg.onboard_slot,
                outcome.bands_written,
                outcome.slot_switched,
                outcome.prompt_updated
            );
            if let Some(slot) = outcome.snapshot.active_slot {
                let summary: Vec<String> = slot
                    .bands
                    .iter()
                    .enumerate()
                    .map(|(i, b)| format!("{}Hz:{:+.1}", ONBOARD_EQ_FREQUENCIES[i], b.gain_db()))
                    .collect();
                println!("Verified DSP EQ: {}", summary.join("  "));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Failed to apply EQ: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_restart_station(dry_run: bool) -> ExitCode {
    let targets = match station::find_targets() {
        Ok(Some(t)) => t,
        Ok(None) => {
            eprintln!("Base station not found.");
            return ExitCode::from(station::EXIT_NOT_FOUND);
        }
        Err(e) => {
            log_error!("Base station restart failed: {e}");
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    if dry_run {
        for id in &targets {
            println!("{id}");
        }
        return ExitCode::SUCCESS;
    }
    log_info!("Restarting base station USB devices: {}", targets.join(", "));
    match station::restart(&targets) {
        Ok(()) => {
            log_info!("Base station USB restart requested");
            println!("Base station USB restart requested.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            log_error!("Base station restart failed: {e}");
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_install_startup() -> ExitCode {
    match install_startup() {
        Ok(cmd) => {
            println!("Installed Windows startup entry: {cmd}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Failed to install startup entry: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_uninstall_startup() -> ExitCode {
    match uninstall_startup() {
        Ok(()) => {
            println!("Removed Windows startup entry.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Failed to remove startup entry: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_select_slot(slot: u8) -> ExitCode {
    if let Ok(resp) = send_request(&IpcRequest::SelectSlot { slot }, 5000) {
        return match resp {
            IpcResponse::State(_) | IpcResponse::Ok(_) => {
                println!("Selected onboard EQ slot {slot} (via background daemon).");
                ExitCode::SUCCESS
            }
            IpcResponse::Error(e) => {
                eprintln!("Failed to select slot {slot}: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let mut cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut dev = match HidDevice::open_alpha2() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    match select_onboard_slot(&mut dev, slot) {
        Ok((_, switched)) => {
            let hw_gains = engine::query_validated_onboard_eq(&mut dev, slot)
                .ok()
                .map(|s| s.gains_db());
            cfg.select_active_slot(slot, hw_gains);
            let _ = cfg.save();
            println!(
                "Onboard EQ slot {slot} active (slot_switched={switched}, bands_written=false)."
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Failed to select slot {slot}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_restore_backup() -> ExitCode {
    if let Ok(resp) = send_request(&IpcRequest::RestoreOnboardBackup, 8000) {
        return match resp {
            IpcResponse::State(_) | IpcResponse::Ok(_) => {
                println!("Restored original onboard EQ backup (via background daemon).");
                ExitCode::SUCCESS
            }
            IpcResponse::Error(e) => {
                eprintln!("Backup restore failed: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let mut cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut dev = match HidDevice::open_alpha2() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let info = match engine::query_device_info(&mut dev) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Failed to query headset: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut controller = profiles::ProfileSyncController::new();
    match controller.restore_backup(&mut dev, &mut cfg, &info, &Config::backup_dir()) {
        Ok(outcome) => {
            let _ = cfg.save();
            println!(
                "Restored onboard EQ backup (slots_written={}, active_slot={}).",
                outcome.slots_written, outcome.audio.playback_eq_index
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Backup restore failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_import_ngenuity(preset_name: &str) -> ExitCode {
    let pref_path = ngenuity_preferences_path();
    match import_preset_from_ngenuity(&pref_path, preset_name) {
        Ok(gains) => {
            let mut cfg = Config::load_or_create().unwrap_or_default();
            let slot = cfg.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
            cfg.set_slot_curve(slot, preset_name, gains);
            cfg.enabled = true;
            if let Err(e) = cfg.save() {
                eprintln!("Failed to save config: {e}");
                return ExitCode::FAILURE;
            }
            let _ = send_request(
                &IpcRequest::WriteSlot {
                    slot,
                    name: preset_name.to_string(),
                    gains_db: gains,
                    activate: true,
                    force: false,
                },
                3000,
            );
            println!(
                "Imported `{preset_name}` from {} into Slot {slot} ({})",
                pref_path.display(),
                Config::config_path().display()
            );
            for (i, g) in gains.iter().enumerate() {
                println!("  {:5} Hz -> {:+6.2} dB", ONBOARD_EQ_FREQUENCIES[i], g);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Import failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!(
        "hyperx-eq {} — Lightweight Rust HyperX Cloud Alpha 2 Wireless onboard DSP EQ & Studio UI\n\
         \n\
         USAGE:\n\
           hyperx-eq                       Start tray daemon and open Equalizer Studio UI\n\
           hyperx-eq --background          Start silently in system tray (used on Windows login)\n\
           hyperx-eq --ui                  Open Equalizer Studio UI window\n\
           hyperx-eq --status              Show headset firmware, battery, and active onboard EQ\n\
           hyperx-eq --apply               Detect headset and apply configured EQ preset once\n\
           hyperx-eq --force-apply         Rewrite onboard EQ slot even if bands already match\n\
           hyperx-eq --enable / --disable  Enable EQ or switch to flat 0.0 dB hardware bypass\n\
           hyperx-eq --slot <1|2|3>        Switch active onboard EQ slot without rewriting flash\n\
           hyperx-eq --restore-backup      Restore this headset's original pre-overwrite onboard EQ backup\n\
           hyperx-eq --prompt-mode <tone|voice>  Switch headset prompt sound mode\n\
           hyperx-eq --lights <on|off|stealth>  Enable, disable, or set base station lights to Stealth\n\
           hyperx-eq --restart-station     Restart the base station's USB devices, like replugging it (admin)\n\
           hyperx-eq --install-startup     Register hyperx-eq to start silently on Windows login\n\
           hyperx-eq --uninstall-startup   Remove Windows login startup entry\n\
           hyperx-eq --import-ngenuity <name>  Import 10-band preset from NGENUITY preferences.json\n\
           hyperx-eq --version             Show the app version",
        env!("CARGO_PKG_VERSION")
    );
}

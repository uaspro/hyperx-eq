#![windows_subsystem = "windows"]

mod audio_routing;
mod autoswitch;
mod battery;
mod buttons;
mod config;
mod engine;
mod hid;
mod indicators;
mod ipc;
mod log;
mod preset_io;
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
use ipc::{DaemonState, IpcRequest, IpcResponse, send_request};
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
    log::install_panic_hook();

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
        Some("--quit") | Some("quit") => quit(DAEMON).print(),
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
    // Only the daemon owns the headset, so only it needs to keep up at full CPU load.
    harden_process_priority();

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

/// Where CLI commands find the running app. Tests point it at their own pipe and mutex.
#[derive(Clone, Copy)]
struct Daemon<'a> {
    pipe: &'a str,
    mutex: &'a str,
}

const DAEMON: Daemon<'static> = Daemon {
    pipe: ipc::PIPE_NAME,
    mutex: startup::SINGLETON_MUTEX_NAME,
};

const DAEMON_OWNS_HEADSET: &str =
    "HyperX EQ is running and owns the headset. Use the app, or run `hyperx-eq --quit` first.";

/// How a CLI command reaches the headset.
enum Route {
    /// The running app took the request and sent this reply.
    Daemon(IpcResponse),
    /// No app is running, so the command may open the headset itself.
    Direct,
}

impl Daemon<'_> {
    /// Send `req` to the running app. A command may open the headset itself only while no app
    /// holds the single-instance mutex: two owners would take each other's HID replies.
    fn ask(self, req: &IpcRequest, timeout_ms: u32) -> Result<Route, String> {
        match ipc::send_request_to(self.pipe, req, timeout_ms) {
            Ok(reply) => Ok(Route::Daemon(reply)),
            Err(e) if startup::instance_running(self.mutex) => {
                Err(format!("HyperX EQ is running but did not answer: {e}"))
            }
            Err(_) => Ok(Route::Direct),
        }
    }

    /// The only place CLI commands open the headset.
    fn open_headset(self) -> Result<HidDevice, String> {
        if startup::instance_running(self.mutex) {
            return Err(DAEMON_OWNS_HEADSET.to_owned());
        }
        HidDevice::open_alpha2().map_err(|e| e.to_string())
    }
}

/// What a CLI command prints, and whether it succeeded.
#[derive(Debug, PartialEq)]
enum Report {
    Done(String),
    Failed(String),
}

impl Report {
    /// Turn the app's reply into the command's result. An `Error` reply fails the command.
    fn from_reply(reply: IpcResponse, done: impl Into<String>, failed: &str) -> Self {
        match reply {
            IpcResponse::State(_) | IpcResponse::Ok(_) => Self::Done(done.into()),
            IpcResponse::Error(e) => Self::Failed(format!("{failed}: {e}")),
        }
    }

    fn exit_code(&self) -> ExitCode {
        match self {
            Self::Done(_) => ExitCode::SUCCESS,
            Self::Failed(_) => ExitCode::FAILURE,
        }
    }

    fn print(self) -> ExitCode {
        let code = self.exit_code();
        match self {
            Self::Done(text) => println!("{text}"),
            Self::Failed(text) => eprintln!("{text}"),
        }
        code
    }
}

/// `--quit`: ask the running app to close.
fn quit(daemon: Daemon) -> Report {
    match daemon.ask(&IpcRequest::QuitDaemon, 1500) {
        Ok(Route::Daemon(reply)) => {
            Report::from_reply(reply, "HyperX EQ is closing.", "Failed to close HyperX EQ")
        }
        Ok(Route::Direct) => Report::Done("HyperX EQ is not running.".to_owned()),
        Err(e) => Report::Failed(e),
    }
}

/// Hand a saved config to the running app (`force` rewrites the EQ even if it matches), or run
/// `direct` when no app is running.
fn update_config(
    daemon: Daemon,
    cfg: &Config,
    force: bool,
    done: String,
    direct: impl FnOnce() -> Report,
) -> Report {
    let req = IpcRequest::UpdateConfig {
        config: Box::new(cfg.clone()),
        force,
    };
    match daemon.ask(&req, 1500) {
        Ok(Route::Daemon(reply)) => Report::from_reply(reply, done, "Failed to apply the change"),
        Ok(Route::Direct) => direct(),
        Err(e) => Report::Failed(e),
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

    let done = format!(
        "EQ {} (synced via background daemon).",
        if enabled { "enabled" } else { "disabled (flat bypass)" }
    );
    update_config(DAEMON, &cfg, false, done, || apply_directly(DAEMON, &cfg, false)).print()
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
    let done = format!("Notification mode set to {:?} (synced via daemon).", mode);
    update_config(DAEMON, &cfg, false, done, || apply_directly(DAEMON, &cfg, false)).print()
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
            if cfg.lighting.enter_stealth_mode() {
                "set to Stealth mode with the recommended alerts turned on"
            } else {
                "set to Stealth mode"
            }
        }
    };
    if let Err(e) = cfg.save() {
        eprintln!("Failed to save config: {e}");
        return ExitCode::FAILURE;
    }
    let done = format!("Station lights {desc} (synced via daemon).");
    update_config(DAEMON, &cfg, false, done, || match DAEMON.open_headset() {
        Ok(mut dev) => match apply_station_lighting(&mut dev, &cfg.lighting) {
            Ok(()) => Report::Done(format!("Station lights {desc}.")),
            Err(e) => Report::Failed(format!("Failed to apply station lighting: {e}")),
        },
        Err(e) => Report::Failed(e),
    })
    .print()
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

    match DAEMON.ask(&IpcRequest::GetState, 1500) {
        Ok(Route::Daemon(IpcResponse::State(st))) => {
            print_daemon_status(&st);
            return ExitCode::SUCCESS;
        }
        Ok(Route::Daemon(IpcResponse::Error(e))) => {
            eprintln!("Failed to read the headset status: {e}");
            return ExitCode::FAILURE;
        }
        Ok(Route::Daemon(IpcResponse::Ok(msg))) => {
            eprintln!("Unexpected reply from the background daemon: {msg}");
            return ExitCode::FAILURE;
        }
        Ok(Route::Direct) => {}
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }

    let mut dev = match DAEMON.open_headset() {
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

/// `--status` while the app runs: it owns the headset, so show what it last read.
fn print_daemon_status(st: &DaemonState) {
    println!("Connection:       {:?} ({})", st.connection, st.last_message);
    if let Some(serial) = &st.serial {
        println!("Serial:           {serial}");
    }
    if let Some(fw) = st.mcu_fw {
        println!("MCU Firmware:     {fw} (0x{fw:04X})");
    }
    if let Some(fw) = st.headset_fw {
        println!("Headset Firmware: 0x{fw:04X}");
    }
    if let Some(bat) = st.battery {
        println!(
            "Battery:          {}%{}",
            bat.percent,
            if bat.charging { " (charging)" } else { "" }
        );
    }
    if let Some(volume) = st.playback_volume {
        let muted = if st.playback_muted == Some(true) { " (muted)" } else { "" };
        println!("Volume:           {volume}%{muted}");
    }
    if let Some(mix) = st.chat_mix_level.and_then(format_chat_mix_raw) {
        println!("Game/Chat Mix:    {mix}");
    }
    if let Some(pm) = st.prompt_mode {
        println!("Prompt Mode:      {:?}", pm);
    }
    if let Some(br) = st.led_brightness {
        println!("Station LEDs:     {}% brightness", br);
    }
    if let Some(profiles) = &st.onboard_profiles {
        for slot in &profiles.slots {
            let marker = if profiles.confirmed_active_slot == Some(slot.index) {
                " [active]"
            } else {
                ""
            };
            let label = st.config.slot_name(slot.index);
            match slot.hardware_gains_db {
                Some(gains) => {
                    let summary: Vec<String> = gains
                        .iter()
                        .enumerate()
                        .map(|(i, g)| format!("{}Hz:{:+.1}", ONBOARD_EQ_FREQUENCIES[i], g))
                        .collect();
                    println!("Slot {} ({label}){marker}: {}", slot.index, summary.join("  "));
                }
                None => println!("Slot {} ({label}){marker}: {:?}", slot.index, slot.status),
            }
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
    apply(DAEMON, &cfg, force_write).print()
}

/// `--apply` / `--force-apply`: the running app applies the config. Only without it does the
/// command open the headset itself.
fn apply(daemon: Daemon, cfg: &Config, force_write: bool) -> Report {
    let done = format!(
        "{} preset `{}` via background daemon.",
        if force_write { "Rewriting" } else { "Applying" },
        cfg.preset_name
    );
    update_config(daemon, cfg, force_write, done, || {
        apply_directly(daemon, cfg, force_write)
    })
}

fn apply_directly(daemon: Daemon, cfg: &Config, force_write: bool) -> Report {
    let mut dev = match daemon.open_headset() {
        Ok(d) => d,
        Err(e) => return Report::Failed(e),
    };

    let _ = apply_station_lighting(&mut dev, &cfg.lighting);
    match apply_preset(&mut dev, cfg, force_write) {
        Ok(outcome) => {
            if !outcome.snapshot.rf_connected {
                return Report::Done(format!(
                    "Base station detected ({}), but headset is sleeping/off.",
                    outcome.snapshot.info.serial
                ));
            }
            let mut text = format!(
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
                text.push_str(&format!("\nVerified DSP EQ: {}", summary.join("  ")));
            }
            Report::Done(text)
        }
        Err(e) => Report::Failed(format!("Failed to apply EQ: {e}")),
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
    match DAEMON.ask(&IpcRequest::SelectSlot { slot }, 5000) {
        Ok(Route::Daemon(reply)) => {
            return Report::from_reply(
                reply,
                format!("Selected onboard EQ slot {slot} (via background daemon)."),
                &format!("Failed to select slot {slot}"),
            )
            .print();
        }
        Ok(Route::Direct) => {}
        Err(e) => return Report::Failed(e).print(),
    }

    let mut cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut dev = match DAEMON.open_headset() {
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
    match DAEMON.ask(&IpcRequest::RestoreOnboardBackup, 8000) {
        Ok(Route::Daemon(reply)) => {
            return Report::from_reply(
                reply,
                "Restored original onboard EQ backup (via background daemon).",
                "Backup restore failed",
            )
            .print();
        }
        Ok(Route::Direct) => {}
        Err(e) => return Report::Failed(e).print(),
    }

    let mut cfg = match Config::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Config error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut dev = match DAEMON.open_headset() {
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
            let mut text = format!(
                "Imported `{preset_name}` from {} into Slot {slot} ({})",
                pref_path.display(),
                Config::config_path().display()
            );
            for (i, g) in gains.iter().enumerate() {
                text.push_str(&format!(
                    "\n  {:5} Hz -> {:+6.2} dB",
                    ONBOARD_EQ_FREQUENCIES[i], g
                ));
            }
            let write = IpcRequest::WriteSlot {
                slot,
                name: preset_name.to_string(),
                gains_db: gains,
                activate: true,
                force: false,
            };
            match DAEMON.ask(&write, 3000) {
                Ok(Route::Daemon(reply)) => {
                    Report::from_reply(reply, text, "The app could not write the imported preset")
                }
                // Saved in the config; the app uses it once it runs.
                Ok(Route::Direct) => Report::Done(text),
                Err(e) => Report::Failed(e),
            }
            .print()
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
           hyperx-eq --quit                Close the running tray app\n\
           hyperx-eq --version             Show the app version",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use startup::acquire_named_instance;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    // ---- WP-D: Hardening and release ----

    /// Test pipe and mutex names, so no test can reach the real app or fall back to the headset.
    fn test_names() -> (String, String) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = format!("{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        (
            format!(r"\\.\pipe\HyperXEQ_cli_test_{id}"),
            format!(r"Local\HyperXEQ_cli_test_{id}"),
        )
    }

    /// A stand-in for the tray app on a test pipe. It records requests and, like the app, stops
    /// serving after a quit request.
    struct FakeApp {
        pipe: String,
        stop: Arc<AtomicBool>,
        requests: Arc<Mutex<Vec<IpcRequest>>>,
        server: Option<JoinHandle<()>>,
    }

    impl FakeApp {
        fn start(pipe: &str, reply: fn(&IpcRequest) -> IpcResponse) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let server = {
                let (pipe, stop, requests) =
                    (pipe.to_owned(), Arc::clone(&stop), Arc::clone(&requests));
                std::thread::spawn(move || {
                    let quit = Arc::clone(&stop);
                    ipc::serve_pipe_at(&pipe, stop, move |req| {
                        let resp = reply(&req);
                        if matches!(req, IpcRequest::QuitDaemon) {
                            quit.store(true, Ordering::Release);
                        }
                        requests.lock().unwrap().push(req);
                        resp
                    });
                })
            };
            while ipc::send_request_to(pipe, &IpcRequest::GetState, 2000).is_err() {
                std::thread::sleep(Duration::from_millis(5));
            }
            requests.lock().unwrap().clear();
            Self {
                pipe: pipe.to_owned(),
                stop,
                requests,
                server: Some(server),
            }
        }

        fn requests(&self) -> Vec<IpcRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for FakeApp {
        fn drop(&mut self) {
            if let Some(server) = self.server.take() {
                self.stop.store(true, Ordering::Release);
                ipc::wake_pipe_at(&self.pipe);
                let _ = server.join();
            }
        }
    }

    /// The body of the first function whose signature starts with `signature`.
    fn function_body<'a>(code: &'a str, signature: &str) -> &'a str {
        let start = code.find(signature).expect(signature);
        let open = start + code[start..].find('{').unwrap();
        let mut depth = 0;
        for (i, c) in code[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &code[open..=open + i];
                    }
                }
                _ => {}
            }
        }
        panic!("unbalanced body of {signature}");
    }

    fn production_code() -> &'static str {
        include_str!("main.rs").split("#[cfg(test)]").next().unwrap()
    }

    #[test]
    fn an_error_reply_fails_the_command_with_its_message() {
        let failed = Report::from_reply(
            IpcResponse::Error("The headset is not connected".to_owned()),
            "Selected onboard EQ slot 2 (via background daemon).",
            "Failed to select slot 2",
        );
        assert_eq!(
            failed,
            Report::Failed("Failed to select slot 2: The headset is not connected".to_owned())
        );
        assert_eq!(failed.exit_code(), ExitCode::FAILURE);

        let done = Report::from_reply(IpcResponse::Ok("ok".to_owned()), "Done.", "Failed");
        assert_eq!(done, Report::Done("Done.".to_owned()));
        assert_eq!(done.exit_code(), ExitCode::SUCCESS);
    }

    #[test]
    fn commands_fail_when_the_app_answers_with_an_error() {
        let (pipe, mutex) = test_names();
        let _app = acquire_named_instance(&mutex).unwrap().unwrap();
        let _fake = FakeApp::start(&pipe, |_| IpcResponse::Error("Config is read-only".to_owned()));
        let daemon = Daemon { pipe: &pipe, mutex: &mutex };

        let report = apply(daemon, &Config::default(), false);
        assert_eq!(
            report,
            Report::Failed("Failed to apply the change: Config is read-only".to_owned())
        );
        assert_eq!(report.exit_code(), ExitCode::FAILURE);
        assert_eq!(
            quit(daemon),
            Report::Failed("Failed to close HyperX EQ: Config is read-only".to_owned())
        );
    }

    #[test]
    fn force_apply_reaches_the_app_with_force() {
        let (pipe, mutex) = test_names();
        // Held like the app holds it, so a missed pipe can never fall back to the headset.
        let _app = acquire_named_instance(&mutex).unwrap().unwrap();
        let fake = FakeApp::start(&pipe, |_| IpcResponse::Ok("synced".to_owned()));
        let daemon = Daemon { pipe: &pipe, mutex: &mutex };
        let cfg = Config::default();

        assert!(matches!(apply(daemon, &cfg, true), Report::Done(_)));
        assert!(matches!(apply(daemon, &cfg, false), Report::Done(_)));

        let forces: Vec<bool> = fake
            .requests()
            .iter()
            .map(|req| match req {
                IpcRequest::UpdateConfig { force, .. } => *force,
                other => panic!("unexpected request {other:?}"),
            })
            .collect();
        assert_eq!(forces, [true, false]);
    }

    #[test]
    fn direct_headset_access_is_refused_while_the_app_runs() {
        let (pipe, mutex) = test_names();
        let daemon = Daemon { pipe: &pipe, mutex: &mutex };
        let app = acquire_named_instance(&mutex).unwrap().unwrap();

        // The app holds its mutex but does not answer: refuse instead of opening the headset.
        assert_eq!(daemon.open_headset().err().as_deref(), Some(DAEMON_OWNS_HEADSET));
        let Err(err) = daemon.ask(&IpcRequest::GetState, 50) else {
            panic!("a silent running app must not let the command use the headset");
        };
        assert!(err.starts_with("HyperX EQ is running but did not answer"), "{err}");
        assert!(matches!(apply(daemon, &Config::default(), true), Report::Failed(_)));

        // Without a running app, a command may use the headset itself.
        drop(app);
        assert!(matches!(daemon.ask(&IpcRequest::GetState, 50), Ok(Route::Direct)));
    }

    #[test]
    fn every_cli_headset_open_checks_for_the_running_app() {
        let code = production_code();
        let open = ["HidDevice::", "open_alpha2("].concat();
        assert_eq!(code.matches(&open).count(), 1, "open the headset only in open_headset");
        let gate = function_body(code, "fn open_headset(");
        assert!(gate.contains(&open));
        assert!(gate.find("instance_running").unwrap() < gate.find(&open).unwrap());
    }

    #[test]
    fn only_the_daemon_raises_its_priority() {
        let code = production_code();
        let call = ["harden_process_priority", "()"].concat();
        assert_eq!(code.matches(&call).count(), 1);
        let daemon = function_body(code, "fn run_daemon_mode(");
        // After the single-instance check, so a second launch that only opens the window does not.
        assert!(daemon.find("acquire_single_instance").unwrap() < daemon.find(&call).unwrap());
        assert!(!function_body(code, "fn main(").contains(&call));
    }

    #[test]
    fn the_panic_hook_is_installed_before_anything_else_runs() {
        let main = function_body(production_code(), "fn main(");
        let hook = main.find("log::install_panic_hook();").expect("panic hook in main");
        assert!(main[..hook].trim_start_matches('{').trim().is_empty());
    }

    #[test]
    fn quit_stops_the_running_app() {
        let (pipe, mutex) = test_names();
        let _app = acquire_named_instance(&mutex).unwrap().unwrap();
        let mut fake = FakeApp::start(&pipe, |_| IpcResponse::Ok("Shutting down".to_owned()));
        let daemon = Daemon { pipe: &pipe, mutex: &mutex };

        assert_eq!(quit(daemon), Report::Done("HyperX EQ is closing.".to_owned()));
        // The server stops on its own, without the shutdown wake.
        fake.server.take().unwrap().join().unwrap();
        assert!(matches!(fake.requests()[..], [IpcRequest::QuitDaemon]));
        assert!(ipc::send_request_to(&pipe, &IpcRequest::GetState, 50).is_err());
    }

    #[test]
    fn quit_without_a_running_app_succeeds() {
        let (pipe, mutex) = test_names();
        let daemon = Daemon { pipe: &pipe, mutex: &mutex };
        assert_eq!(quit(daemon), Report::Done("HyperX EQ is not running.".to_owned()));
    }
}

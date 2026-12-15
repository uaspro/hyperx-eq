//! `DaemonState` and tray status updates, and the battery bookkeeping behind them.

use super::{MonitorStatus, SharedState, TrayColor, WM_BATTERY_LOW, WM_STATUS_UPDATE};
use crate::battery::{Reading, format_time_left};
use crate::config::Config;
use crate::ipc::{
    BatteryInfoDto, ConnectionState, DaemonState, MicrophoneState, OnboardProfilesState,
};
use crate::log_info;
use crate::protocol::{
    BatteryInfo, GenericAudioSettings, MicrophoneSettings, PromptSoundMode,
    playback_volume_raw_to_percent,
};
use crate::startup::is_startup_enabled;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{HWND, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// How long the monitor waits after a pass that found the headset away: until a notification or a
/// request wakes it, never on a timer. The base station hung several times (acknowledging every
/// command, answering none, until it was unplugged) after the headset had gone while the monitor
/// asked it about the headset every 10 s.
pub(super) const WAIT_FOR_HEADSET_MS: u32 = u32::MAX;

pub(super) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(super) fn update_audio_state(st: &mut DaemonState, audio: &GenericAudioSettings) {
    st.playback_volume = Some(playback_volume_raw_to_percent(audio.playback_level));
    st.playback_muted = Some(!audio.playback_unmuted);
    st.chat_mix_level = Some(audio.chat_mix_level);
    update_microphone_state(st, audio);
}

pub(super) fn update_microphone_state(st: &mut DaemonState, audio: &GenericAudioSettings) {
    let settings = MicrophoneSettings::from(audio);
    st.microphone = settings.levels_valid().then(|| MicrophoneState {
        session: st
            .microphone
            .map_or_else(new_microphone_session, |mic| mic.session),
        muted: audio.microphone_muted,
        settings,
    });
    st.last_sync_unix_seconds = Some(unix_now());
}

pub(super) fn new_microphone_session() -> u64 {
    static LAST_SESSION: AtomicU64 = AtomicU64::new(0);
    // Include the daemon's wall clock so an old UI cannot reuse a session after a tray restart.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos() as u64);
    LAST_SESSION.fetch_max(now, Ordering::Relaxed);
    LAST_SESSION.fetch_add(1, Ordering::Relaxed) + 1
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_sync_outcome_to_state(
    shared: &Arc<SharedState>,
    hwnd_usize: usize,
    cfg: &Config,
    outcome: &crate::profiles::ProfileSyncOutcome,
    last_battery: &mut Option<BatteryInfo>,
    last_prompt: &mut Option<PromptSoundMode>,
    last_brightness: &mut Option<u8>,
    last_synced_config: &mut Option<Config>,
) -> u32 {
    if let Some(br) = outcome.snapshot.led_brightness {
        *last_brightness = Some(br);
    }
    if !outcome.snapshot.rf_connected {
        *last_synced_config = None;
        update_all_state(
            shared,
            hwnd_usize,
            MonitorStatus {
                color: TrayColor::Amber,
                headline: "Base station ready • Headset sleeping".to_string(),
                tooltip: format!("HyperX EQ — Waiting for headset ({})", cfg.preset_name),
            },
            ConnectionState::HeadsetSleeping,
            cfg,
            None,
            None,
            None,
            *last_brightness,
            Some(outcome.profiles.clone()),
            "Headset sleeping",
        );
        return WAIT_FOR_HEADSET_MS;
    }

    *last_synced_config = Some(cfg.clone());
    if let Some(b) = outcome.snapshot.battery {
        *last_battery = Some(b);
        // Before `update_all_state` marks the link live, so a reconnect read is not a drop.
        record_battery(shared, hwnd_usize, b, cfg.low_battery_notification);
    }
    if let Some(pm) = outcome.snapshot.prompt_mode {
        *last_prompt = Some(pm);
    }
    if outcome.bands_written > 0 || outcome.slot_switched || outcome.prompt_updated {
        // Deliberately omit raw serial numbers from logs.
        log_info!(
            "Synced `{}` (enabled={}) to slot {} (bands_written={}, slot_switched={}, prompt_updated={})",
            cfg.slot_name(cfg.onboard_slot),
            cfg.enabled,
            cfg.onboard_slot,
            outcome.bands_written,
            outcome.slot_switched,
            outcome.prompt_updated
        );
    }
    let minutes_left = shared.daemon_state.lock().unwrap().battery_minutes_left;
    let bat_str = battery_suffix(*last_battery, minutes_left);
    let slot_label = cfg.slot_name(cfg.onboard_slot);
    let (color, conn, headline, tooltip) = if cfg.enabled {
        (
            TrayColor::Green,
            ConnectionState::Active,
            format!(
                "Cloud Alpha 2 • Slot {} ({}){}",
                cfg.onboard_slot, slot_label, bat_str
            ),
            format!(
                "HyperX EQ — Slot {}: {}{}",
                cfg.onboard_slot, slot_label, bat_str
            ),
        )
    } else {
        (
            TrayColor::Amber,
            ConnectionState::Bypassed,
            format!("Cloud Alpha 2 • EQ Disabled (Flat){}", bat_str),
            format!("HyperX EQ — Bypassed (Flat){}", bat_str),
        )
    };
    update_all_state(
        shared,
        hwnd_usize,
        MonitorStatus {
            color,
            headline,
            tooltip,
        },
        conn,
        cfg,
        *last_battery,
        outcome.snapshot.audio_settings.as_ref(),
        *last_prompt,
        *last_brightness,
        Some(outcome.profiles.clone()),
        if cfg.enabled {
            "HW DSP Synced"
        } else {
            "EQ Bypassed"
        },
    );
    60_000
}

/// Feed one battery reading to the low-battery notification and the time-left estimate, which
/// lands in `DaemonState`. Returns true when the notification should show. A reading counts as a
/// drop only when the headset link was already up; the first one after it comes back does not.
pub(super) fn observe_battery(shared: &SharedState, battery: BatteryInfo, notify: bool) -> bool {
    let mut st = shared.daemon_state.lock().unwrap();
    let reading = if st.connection.audio_is_live() {
        Reading::Live
    } else {
        Reading::Reconnect
    };
    let mut watch = shared.battery_watch.lock().unwrap();
    let show = watch.observe(battery, reading, notify, Instant::now());
    st.battery_minutes_left = watch.minutes_left();
    show
}

/// [`observe_battery`], then ask the tray window to show the notification when it is due.
/// Returns the minutes left, if known.
pub(super) fn record_battery(
    shared: &SharedState,
    hwnd_usize: usize,
    battery: BatteryInfo,
    notify: bool,
) -> Option<u32> {
    if observe_battery(shared, battery, notify) && hwnd_usize != 0 {
        log_info!("Battery low ({}%); showing a Windows notification", battery.percent);
        unsafe {
            PostMessageW(hwnd_usize as HWND, WM_BATTERY_LOW, battery.percent as WPARAM, 0)
        };
    }
    shared.daemon_state.lock().unwrap().battery_minutes_left
}

/// Battery part of the tray status and tooltip: " • 64%", " • 64% (charging)" or
/// " • 64%, about 12 h left".
pub(super) fn battery_suffix(battery: Option<BatteryInfo>, minutes_left: Option<u32>) -> String {
    match (battery, minutes_left) {
        (Some(b), _) if b.charging => format!(" • {}% (charging)", b.percent),
        (Some(b), Some(m)) => format!(" • {}%, about {} left", b.percent, format_time_left(m)),
        (Some(b), None) => format!(" • {}%", b.percent),
        (None, _) => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn update_all_state(
    shared: &Arc<SharedState>,
    hwnd_usize: usize,
    new_status: MonitorStatus,
    connection: ConnectionState,
    cfg: &Config,
    battery: Option<BatteryInfo>,
    audio: Option<&GenericAudioSettings>,
    prompt_mode: Option<PromptSoundMode>,
    led_brightness: Option<u8>,
    onboard_profiles: Option<OnboardProfilesState>,
    last_message: &str,
) {
    if let Ok(mut guard) = shared.status.lock() {
        *guard = new_status;
    }
    if let Ok(mut st) = shared.daemon_state.lock() {
        st.connection = connection;
        if !connection.audio_is_live() || audio.is_none() {
            st.microphone = None;
        }
        if connection.audio_is_live() {
            if let Some(b) = battery {
                st.battery = Some(BatteryInfoDto::from(b));
            }
            if let Some(audio) = audio {
                update_audio_state(&mut st, audio);
            }
            if prompt_mode.is_some() {
                st.prompt_mode = prompt_mode;
            }
        }
        if led_brightness.is_some() {
            st.led_brightness = led_brightness;
        }
        if onboard_profiles.is_some() {
            st.onboard_profiles = onboard_profiles;
        }
        st.startup_enabled = is_startup_enabled();
        st.config = cfg.clone();
        st.syncing = false;
        st.last_message = last_message.to_string();
    }
    unsafe {
        PostMessageW(hwnd_usize as HWND, WM_STATUS_UPDATE, 0, 0);
    }
}

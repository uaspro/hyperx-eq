//! Smart RGB station indicators, Stealth mode orchestration, and pure frame builders.
//!
//! Keeps event overlays strictly separate from permanent `StationLightingConfig` settings,
//! reuses verified Profile 1 (21-LED ring), Profile 2 (6 buttons with `[0, 0, 1]` off sentinel),
//! and brightness (`0x40 0x01`) packets without continuous USB streaming or extra polling loops.
//!
//! ## Deterministic cue priority (highest to lowest)
//! 5. `RfDisconnect` — short wireless link-loss alert while the USB base station stays reachable.
//! 4. `LowBattery` — brief amber pulse when charge crosses below 15% while not charging.
//! 3. `Volume`, `ChatMix`, `ProfileSelected`, `BatteryCheck` — direct live input or check actions.
//! 2. `MicMuted`, `SidetoneEnabled` — brief key cues (used in Stealth or non-steady Normal mode).
//! 1. `ChargingComplete` — passive green cue on a genuine charging transition to 100%.
//!
//! Higher or equal priority replaces the active brief cue with a fresh 2-second deadline and
//! monotonically increasing generation token; lower priority does not interrupt a higher-priority
//! active cue. Expired timers only clear the cue whose own deadline has elapsed.
//!
//! ## Status keys
//! Mic is muted and Sidetone is on light one station key each. By default that key follows the
//! station's key table ([`StatusKeys::resolve`]), so a remap or restore moves the light with it.

use crate::buttons::{MediaDacAction, StationAction, StationButtonTable};
use crate::config::{
    SmartIndicatorsConfig, StationLightingConfig, StationLightingMode, StatusKeyChoice,
};
use crate::engine::{
    EngineError, StationHardwareFrame, apply_station_frame_diff, build_rotary_knob_frames,
    volume_meter_frame,
};
use crate::hid::{HidError, HidTransport};
use crate::ipc::{ActiveProfileCue, StationButtonsState};
use crate::protocol::{
    BatteryInfo, GenericAudioSettings, STATION_BUTTON_COUNT, STATION_RING_LED_COUNT,
    chat_mix_raw_to_step, srgb_to_linear_led,
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Standard hold duration for brief Smart RGB cues and Stealth return to darkness.
pub const CUE_HOLD: Duration = Duration::from_secs(2);

/// Battery percentage threshold below which Low Battery fires (`percent < 15` and `!charging`).
pub const LOW_BATTERY_THRESHOLD: u8 = 15;

/// Indicator sRGB colors (converted via `srgb_to_linear_led` before sending to hardware).
pub const COLOR_MIC_MUTE: [u8; 3] = [255, 0, 0];
pub const COLOR_SIDETONE: [u8; 3] = [165, 0, 255];
pub const COLOR_MIX_GAME: [u8; 3] = [0, 180, 255];
pub const COLOR_MIX_CENTER: [u8; 3] = [255, 255, 255];
pub const COLOR_MIX_CHAT: [u8; 3] = [255, 140, 0];
pub const COLOR_BATTERY_OK: [u8; 3] = [0, 230, 90];
pub const COLOR_LOW_BATTERY: [u8; 3] = [255, 165, 0];
pub const COLOR_RF_DISCONNECT: [u8; 3] = [255, 36, 48];
pub const COLOR_CHARGING_COMPLETE: [u8; 3] = [0, 255, 90];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueKind {
    Volume,
    MicMute,
    Sidetone,
    ChatMix,
    ProfileSwitch,
    BatteryCheck,
    LowBattery,
    RfDisconnect,
    ChargingComplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CueEvent {
    Volume { percent: u8 },
    MicMuted,
    SidetoneEnabled,
    ChatMix { raw: u8 },
    ProfileSelected { slot: u8, color: [u8; 3] },
    BatteryCheck { percent: u8 },
    LowBattery { percent: u8 },
    RfDisconnect,
    ChargingComplete,
}

impl CueEvent {
    pub fn kind(self) -> CueKind {
        match self {
            Self::Volume { .. } => CueKind::Volume,
            Self::MicMuted => CueKind::MicMute,
            Self::SidetoneEnabled => CueKind::Sidetone,
            Self::ChatMix { .. } => CueKind::ChatMix,
            Self::ProfileSelected { .. } => CueKind::ProfileSwitch,
            Self::BatteryCheck { .. } => CueKind::BatteryCheck,
            Self::LowBattery { .. } => CueKind::LowBattery,
            Self::RfDisconnect => CueKind::RfDisconnect,
            Self::ChargingComplete => CueKind::ChargingComplete,
        }
    }

    /// Deterministic cue priority (`5` = highest, `1` = lowest).
    pub fn priority(self) -> u8 {
        match self {
            Self::RfDisconnect => 5,
            Self::LowBattery { .. } => 4,
            Self::Volume { .. }
            | Self::ChatMix { .. }
            | Self::ProfileSelected { .. }
            | Self::BatteryCheck { .. } => 3,
            Self::MicMuted | Self::SidetoneEnabled => 2,
            Self::ChargingComplete => 1,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Volume { percent } => format!("Volume {}%", percent.min(100)),
            Self::MicMuted => "Mic muted".to_owned(),
            Self::SidetoneEnabled => "Sidetone on".to_owned(),
            Self::ChatMix { raw } => match chat_mix_raw_to_step(raw) {
                Ok(0) => "Game/Chat centered".to_owned(),
                Ok(step) if step < 0 => format!("Game/Chat · Game {step}"),
                Ok(step) => format!("Game/Chat · Chat +{step}"),
                Err(_) => "Game/Chat".to_owned(),
            },
            Self::ProfileSelected { slot, .. } => format!("EQ slot {slot}"),
            Self::BatteryCheck { percent } => format!("Battery {}%", percent.min(100)),
            Self::LowBattery { percent } => format!("Low battery ({}%)", percent.min(100)),
            Self::RfDisconnect => "Headset disconnected".to_owned(),
            Self::ChargingComplete => "Fully charged".to_owned(),
        }
    }
}

/// Returns true when `lighting` permits displaying `kind` right now.
pub fn allows_cue(lighting: &StationLightingConfig, kind: CueKind) -> bool {
    match kind {
        CueKind::Volume => return lighting.shows_volume(),
        // "Show battery on station" is something the user asks for, not an alert: it shows in
        // every lights mode, like a preview.
        CueKind::BatteryCheck => return true,
        _ => {}
    }
    if !lighting.allows_smart_cues() {
        return false;
    }
    match kind {
        CueKind::Volume | CueKind::BatteryCheck => true,
        CueKind::MicMute => lighting.indicators.mic_mute,
        CueKind::Sidetone => lighting.indicators.sidetone,
        CueKind::ChatMix => lighting.indicators.chat_mix,
        CueKind::ProfileSwitch => lighting.indicators.profile_switch,
        CueKind::LowBattery => lighting.indicators.low_battery,
        CueKind::RfDisconnect => lighting.indicators.rf_disconnect,
        CueKind::ChargingComplete => lighting.indicators.charging_complete,
    }
}

/// An alert that lights one station key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusAlert {
    MicMute,
    Sidetone,
}

impl StatusAlert {
    fn choice(self, indicators: &SmartIndicatorsConfig) -> StatusKeyChoice {
        match self {
            Self::MicMute => indicators.mic_mute_key_choice(),
            Self::Sidetone => indicators.sidetone_key_choice(),
        }
    }

    /// The action that is this alert (Mic mute, Toggle sidetone).
    fn is_main_action(self, action: StationAction) -> bool {
        let wanted = match self {
            Self::MicMute => MediaDacAction::MicMute,
            Self::Sidetone => MediaDacAction::SidetoneToggle,
        };
        action == StationAction::MediaDac(wanted)
    }

    /// Any action on the same control (mic gain, sidetone level), including the main one.
    fn is_related_action(self, action: StationAction) -> bool {
        use MediaDacAction as M;
        let StationAction::MediaDac(action) = action else {
            return false;
        };
        match self {
            Self::MicMute => {
                matches!(action, M::MicMute | M::MicGainPage | M::MicVolumeUp | M::MicVolumeDown)
            }
            Self::Sidetone => matches!(
                action,
                M::SidetoneToggle | M::SidetonePage | M::SidetoneUp | M::SidetoneDown
            ),
        }
    }

    /// First key (`1..=6`) in `table` whose record passes `wanted`.
    fn find_key(table: &StationButtonTable, wanted: impl Fn(StationAction) -> bool) -> Option<u8> {
        table
            .records
            .iter()
            .filter(|r| (1..=STATION_BUTTON_COUNT as u8).contains(&r.source_key()))
            .find(|r| wanted(r.action()))
            .map(|r| r.source_key())
    }

    /// The automatic key: the one carrying the main action (Mic mute), else one carrying a related
    /// action (Mic gain; factory Key 1), else none. Sidetone likewise (factory Key 3).
    fn auto_key(self, table: &StationButtonTable) -> Option<u8> {
        Self::find_key(table, |a| self.is_main_action(a))
            .or_else(|| Self::find_key(table, |a| self.is_related_action(a)))
    }

    fn key_has_action(self, table: &StationButtonTable, key: u8) -> bool {
        table
            .records
            .iter()
            .any(|r| r.source_key() == key && self.is_related_action(r.action()))
    }
}

/// Run `f` on `table`, or on the factory table when the station's table is unknown (not read
/// yet, firmware that cannot report it, or a failed read).
fn with_table<R>(table: Option<&StationButtonTable>, f: impl FnOnce(&StationButtonTable) -> R) -> R {
    match table {
        Some(table) => f(table),
        None => f(&StationButtonTable::factory_default()),
    }
}

/// The key setting for `alert` as the user sees it: `Some(1..=6)` for a fixed key, `None` for
/// automatic. 1.1.0's stored default only counts as a fixed key while it carries a matching action.
pub fn status_key_setting(
    alert: StatusAlert,
    indicators: &SmartIndicatorsConfig,
    table: Option<&StationButtonTable>,
) -> Option<u8> {
    match alert.choice(indicators) {
        StatusKeyChoice::Auto => None,
        StatusKeyChoice::Key(key) => Some(key),
        StatusKeyChoice::LegacyDefault(key) => {
            with_table(table, |t| alert.key_has_action(t, key)).then_some(key)
        }
    }
}

/// Physical key (`1..=6`) that lights for `alert`, or `None` when no key fits.
pub fn status_key(
    alert: StatusAlert,
    indicators: &SmartIndicatorsConfig,
    table: Option<&StationButtonTable>,
) -> Option<u8> {
    status_key_setting(alert, indicators, table).or_else(|| with_table(table, |t| alert.auto_key(t)))
}

/// 0-based station keys lit by Mic is muted and Sidetone is on (`None`: no key fits).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusKeys {
    pub mic_mute: Option<usize>,
    pub sidetone: Option<usize>,
}

impl StatusKeys {
    /// Resolve the configured keys against the station's current key `table` (`None` = unknown,
    /// so the factory table is assumed).
    pub fn resolve(indicators: &SmartIndicatorsConfig, table: Option<&StationButtonTable>) -> Self {
        let index = |alert| status_key(alert, indicators, table).map(|key| key as usize - 1);
        Self {
            mic_mute: index(StatusAlert::MicMute),
            sidetone: index(StatusAlert::Sidetone),
        }
    }

    fn for_cue(self, event: CueEvent) -> Option<Option<usize>> {
        match event {
            CueEvent::MicMuted => Some(self.mic_mute),
            CueEvent::SidetoneEnabled => Some(self.sidetone),
            _ => None,
        }
    }
}

/// Confirmed live microphone & monitoring state (never populated from stale/offline readings).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfirmedAudioIndicators {
    pub mic_muted: bool,
    pub sidetone_enabled: bool,
}

impl From<&GenericAudioSettings> for ConfirmedAudioIndicators {
    fn from(audio: &GenericAudioSettings) -> Self {
        Self {
            mic_muted: audio.microphone_muted,
            sidetone_enabled: audio.sidetone_enabled,
        }
    }
}

/// Proportional 21-LED volume meter in sRGB (`0..=100%`).
pub fn volume_ring_srgb(color: [u8; 3], percent: u8) -> [[u8; 3]; STATION_RING_LED_COUNT] {
    let lit = (percent.min(100) as usize * STATION_RING_LED_COUNT + 50) / 100;
    let mut frame = [[0u8; 3]; STATION_RING_LED_COUNT];
    for slot in frame.iter_mut().take(lit) {
        *slot = color;
    }
    frame
}

/// Proportional 21-LED green battery gauge in sRGB (`0..=100%`).
pub fn battery_ring_srgb(percent: u8) -> [[u8; 3]; STATION_RING_LED_COUNT] {
    volume_ring_srgb(COLOR_BATTERY_OK, percent)
}

/// Game/Chat balance meter on the 21-LED ring in sRGB. LED `0` sits at the bottom of the ring
/// (6 o'clock) and the index runs clockwise, as seen from the front of the station:
/// - `128` (centered): ONLY LED `0` lit in crisp white — unambiguous center marker.
/// - `127..=123` (Game `-1..=-5`): right arc (LEDs `20` down to `11`, 2 LEDs per step) in cyan-blue.
/// - `129..=133` (Chat `+1..=+5`): left arc (LEDs `1` up to `10`, 2 LEDs per step) in warm amber.
pub fn chat_mix_ring_srgb(raw: u8) -> [[u8; 3]; STATION_RING_LED_COUNT] {
    let mut frame = [[0u8; 3]; STATION_RING_LED_COUNT];
    let Ok(step) = chat_mix_raw_to_step(raw) else {
        return frame;
    };
    if step == 0 {
        frame[0] = COLOR_MIX_CENTER;
    } else if step < 0 {
        let count = ((-step) as usize * 2).min(10);
        for k in 1..=count {
            frame[STATION_RING_LED_COUNT - k] = COLOR_MIX_GAME;
        }
    } else {
        let count = (step as usize * 2).min(10);
        for slot in frame.iter_mut().skip(1).take(count) {
            *slot = COLOR_MIX_CHAT;
        }
    }
    frame
}

/// Dim an sRGB key color to `percent` brightness. The station's global brightness command only
/// dims the ring, so key colors are scaled here: the factor is applied in the same gamma-2.2
/// space `srgb_to_linear_led` uses, so a key at 50% emits half the light, like the ring.
pub fn dim_key_srgb(rgb: [u8; 3], percent: u8) -> [u8; 3] {
    if percent >= 100 || rgb == [0, 0, 0] {
        return rgb;
    }
    let factor = (percent as f32 / 100.0).powf(1.0 / 2.2);
    rgb.map(|c| (c as f32 * factor).round() as u8)
}

fn scale_rgb(rgb: [u8; 3], factor: f32) -> [u8; 3] {
    let f = factor.clamp(0.0, 1.0);
    rgb.map(|c| (c as f32 * f).round() as u8)
}

/// Brief smooth flash sequence in the selected onboard profile slot's sRGB color.
pub fn profile_flash_frames_srgb(
    slot_color: [u8; 3],
) -> (Vec<[[u8; 3]; STATION_RING_LED_COUNT]>, u16) {
    const ENVELOPE: [f32; 8] = [1.0, 0.85, 0.45, 0.22, 0.45, 0.85, 1.0, 0.90];
    let frames = ENVELOPE
        .iter()
        .map(|&f| [scale_rgb(slot_color, f); STATION_RING_LED_COUNT])
        .collect();
    (frames, 90)
}

/// Brief amber pulse sequence for charge dropping below 15% while not charging.
pub fn low_battery_frames_srgb() -> (Vec<[[u8; 3]; STATION_RING_LED_COUNT]>, u16) {
    const ENVELOPE: [f32; 8] = [1.0, 0.72, 0.34, 0.12, 0.34, 0.72, 1.0, 0.84];
    let frames = ENVELOPE
        .iter()
        .map(|&f| [scale_rgb(COLOR_LOW_BATTERY, f); STATION_RING_LED_COUNT])
        .collect();
    (frames, 110)
}

/// Short link-loss cue: two split opposing warning arcs pulsing in alert red with dark top/bottom
/// gaps (`0`, `10`, `11`) to visually signify a broken wireless link.
pub fn rf_disconnect_frames_srgb() -> (Vec<[[u8; 3]; STATION_RING_LED_COUNT]>, u16) {
    const ENVELOPE: [f32; 8] = [1.0, 0.55, 0.12, 0.0, 1.0, 0.55, 0.12, 0.0];
    let frames = ENVELOPE
        .iter()
        .map(|&f| {
            let color = scale_rgb(COLOR_RF_DISCONNECT, f);
            let mut frame = [[0u8; 3]; STATION_RING_LED_COUNT];
            for (i, slot) in frame.iter_mut().enumerate() {
                if (1..=9).contains(&i) || (12..=20).contains(&i) {
                    *slot = color;
                }
            }
            frame
        })
        .collect();
    (frames, 90)
}

/// Brief green completion glow on a genuine charging transition to 100%.
pub fn charging_complete_frames_srgb() -> (Vec<[[u8; 3]; STATION_RING_LED_COUNT]>, u16) {
    const ENVELOPE: [f32; 8] = [1.0, 0.90, 0.65, 0.42, 0.65, 0.90, 1.0, 0.95];
    let frames = ENVELOPE
        .iter()
        .map(|&f| [scale_rgb(COLOR_CHARGING_COMPLETE, f); STATION_RING_LED_COUNT])
        .collect();
    (frames, 100)
}

/// Convert sRGB ring frames to linear hardware PWM RGB via `srgb_to_linear_led`.
pub fn srgb_frames_to_linear(
    frames: &[[[u8; 3]; STATION_RING_LED_COUNT]],
) -> Vec<[[u8; 3]; STATION_RING_LED_COUNT]> {
    frames
        .iter()
        .map(|frame| frame.map(srgb_to_linear_led))
        .collect()
}

/// Compose effective sRGB colors for all 6 station buttons by layering optional steady indicators
/// (Normal mode only) and any active brief key cue on top of permanent button settings, on the
/// status `keys`. Never mutates `lighting`; returns `[0, 0, 0]` for dark keys (`BUTTON_OFF_RGB`
/// on wire).
pub fn compose_button_colors(
    lighting: &StationLightingConfig,
    keys: StatusKeys,
    steady_audio: Option<ConfirmedAudioIndicators>,
    active_cue: Option<CueEvent>,
) -> [[u8; 3]; STATION_BUTTON_COUNT] {
    let mut buttons = lighting.effective_button_colors();

    // Steady overlays apply ONLY in Normal mode with `steady_in_normal` enabled and confirmed
    // live headset state — never in Stealth or Off (zero persistent light leakage) and never
    // from stale disconnected state.
    if lighting.steady_keys_active()
        && let Some(audio) = steady_audio
    {
        if lighting.indicators.sidetone
            && audio.sidetone_enabled
            && let Some(key) = keys.sidetone
        {
            buttons[key] = COLOR_SIDETONE;
        }
        // Mic mute takes precedence if both indicators target the same key.
        if lighting.indicators.mic_mute
            && audio.mic_muted
            && let Some(key) = keys.mic_mute
        {
            buttons[key] = COLOR_MIC_MUTE;
        }
    }

    match active_cue {
        Some(CueEvent::SidetoneEnabled) => {
            if let Some(key) = keys.sidetone {
                buttons[key] = COLOR_SIDETONE;
            }
        }
        Some(CueEvent::MicMuted) => {
            if let Some(key) = keys.mic_mute {
                buttons[key] = COLOR_MIC_MUTE;
            }
        }
        _ => {}
    }

    buttons
}

/// Render the complete hardware state (`brightness`, Profile 1 ring frames, Profile 2 button colors)
/// for the latest `lighting` config, its status `keys`, optional confirmed live audio state, and
/// optional active cue.
pub fn render_hardware_frame(
    lighting: &StationLightingConfig,
    keys: StatusKeys,
    steady_audio: Option<ConfirmedAudioIndicators>,
    active_cue: Option<CueEvent>,
) -> StationHardwareFrame {
    let button_colors = compose_button_colors(lighting, keys, steady_audio, active_cue);

    if let Some(cue) = active_cue {
        let brightness = if lighting.mode() == StationLightingMode::Normal && lighting.brightness > 0
        {
            lighting.brightness.min(100)
        } else {
            lighting.volume_brightness()
        };
        let button_colors = button_colors.map(|rgb| dim_key_srgb(rgb, brightness));
        let (ring_frames, ring_speed_ms) = match cue {
            CueEvent::Volume { percent } => {
                (vec![volume_meter_frame(lighting.ring_color, percent)], 0)
            }
            CueEvent::ChatMix { raw } => {
                (srgb_frames_to_linear(&[chat_mix_ring_srgb(raw)]), 0)
            }
            CueEvent::ProfileSelected { color, .. } => {
                let (frames, speed) = profile_flash_frames_srgb(color);
                (srgb_frames_to_linear(&frames), speed)
            }
            CueEvent::BatteryCheck { percent } => {
                (srgb_frames_to_linear(&[battery_ring_srgb(percent)]), 0)
            }
            CueEvent::LowBattery { .. } => {
                let (frames, speed) = low_battery_frames_srgb();
                (srgb_frames_to_linear(&frames), speed)
            }
            CueEvent::RfDisconnect => {
                let (frames, speed) = rf_disconnect_frames_srgb();
                (srgb_frames_to_linear(&frames), speed)
            }
            CueEvent::ChargingComplete => {
                let (frames, speed) = charging_complete_frames_srgb();
                (srgb_frames_to_linear(&frames), speed)
            }
            CueEvent::MicMuted | CueEvent::SidetoneEnabled => build_rotary_knob_frames(lighting),
        };
        return StationHardwareFrame {
            brightness,
            ring_frames,
            ring_speed_ms,
            button_colors,
        };
    }

    let (ring_frames, ring_speed_ms) = build_rotary_knob_frames(lighting);
    let any_button_lit = button_colors.iter().any(|rgb| *rgb != [0, 0, 0]);
    let brightness = match lighting.mode() {
        StationLightingMode::Off | StationLightingMode::Stealth => 0,
        StationLightingMode::Normal => {
            if lighting.brightness == 0 || (!lighting.ring_enabled && !any_button_lit) {
                0
            } else {
                lighting.brightness.min(100)
            }
        }
    };

    StationHardwareFrame {
        brightness,
        ring_frames,
        ring_speed_ms,
        button_colors: button_colors.map(|rgb| dim_key_srgb(rgb, brightness)),
    }
}

/// Rendered local UI preview snapshot in sRGB (never mutates `StationLightingConfig` or hardware).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewFrame {
    pub ring: [[u8; 3]; STATION_RING_LED_COUNT],
    pub buttons: [[u8; 3]; STATION_BUTTON_COUNT],
    pub brightness: u8,
    pub animated: bool,
}

/// Render an interactive local preview of `cue` in sRGB using the exact same LED layouts as the
/// hardware encoder. Respects `reduced_motion` by freezing animated pulse frames on frame 0.
pub fn render_preview_srgb(
    lighting: &StationLightingConfig,
    keys: StatusKeys,
    cue: CueEvent,
    elapsed_secs: f32,
    reduced_motion: bool,
) -> PreviewFrame {
    let pick_frame = |frames: &[[[u8; 3]; STATION_RING_LED_COUNT]], speed_ms: u16| -> ([[u8; 3]; STATION_RING_LED_COUNT], bool) {
        if frames.is_empty() {
            return ([[0, 0, 0]; STATION_RING_LED_COUNT], false);
        }
        if reduced_motion || speed_ms == 0 || frames.len() == 1 {
            return (frames[0], false);
        }
        let idx = ((elapsed_secs.max(0.0) * 1000.0) / speed_ms as f32) as usize % frames.len();
        (frames[idx], true)
    };

    let brightness = if lighting.mode() == StationLightingMode::Normal {
        lighting.brightness.clamp(50, 100)
    } else {
        lighting.volume_brightness()
    };
    let buttons = compose_button_colors(lighting, keys, None, Some(cue));

    let (ring, animated) = match cue {
        CueEvent::Volume { percent } => (volume_ring_srgb(lighting.ring_color, percent), false),
        CueEvent::ChatMix { raw } => (chat_mix_ring_srgb(raw), false),
        CueEvent::ProfileSelected { color, .. } => {
            let (frames, speed) = profile_flash_frames_srgb(color);
            pick_frame(&frames, speed)
        }
        CueEvent::BatteryCheck { percent } => (battery_ring_srgb(percent), false),
        CueEvent::LowBattery { .. } => {
            let (frames, speed) = low_battery_frames_srgb();
            pick_frame(&frames, speed)
        }
        CueEvent::RfDisconnect => {
            let (frames, speed) = rf_disconnect_frames_srgb();
            pick_frame(&frames, speed)
        }
        CueEvent::ChargingComplete => {
            let (frames, speed) = charging_complete_frames_srgb();
            pick_frame(&frames, speed)
        }
        CueEvent::MicMuted | CueEvent::SidetoneEnabled => {
            let ring = if lighting.mode() == StationLightingMode::Normal && lighting.ring_enabled {
                [lighting.ring_color; STATION_RING_LED_COUNT]
            } else {
                [[0, 0, 0]; STATION_RING_LED_COUNT]
            };
            (ring, false)
        }
    };

    PreviewFrame {
        ring,
        buttons,
        brightness,
        animated,
    }
}

/// Tracks battery threshold crossings (`< 15%` low battery, genuine charging -> 100% full)
/// without repeating for identical readings, firing while charging, or replaying on reconnect.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BatteryCueTracker {
    initialized: bool,
    low_alerted: bool,
    saw_charging_below_full: bool,
    full_alerted: bool,
}

impl BatteryCueTracker {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe(&mut self, battery: BatteryInfo) -> Option<CueEvent> {
        if !self.initialized {
            self.initialized = true;
            self.low_alerted = battery.percent < LOW_BATTERY_THRESHOLD;
            self.saw_charging_below_full = battery.charging && battery.percent < 100;
            self.full_alerted = battery.percent >= 100;
            return None;
        }

        if battery.charging && battery.percent < 100 {
            self.saw_charging_below_full = true;
            self.full_alerted = false;
        } else if !battery.charging && battery.percent < 100 {
            self.saw_charging_below_full = false;
            self.full_alerted = false;
        } else if battery.percent >= 100 && self.saw_charging_below_full && !self.full_alerted {
            self.full_alerted = true;
            self.saw_charging_below_full = false;
            self.low_alerted = false;
            return Some(CueEvent::ChargingComplete);
        }

        if battery.percent >= LOW_BATTERY_THRESHOLD {
            self.low_alerted = false;
            None
        } else if !battery.charging && !self.low_alerted {
            self.low_alerted = true;
            Some(CueEvent::LowBattery {
                percent: battery.percent,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveCue {
    event: CueEvent,
    expires_at: Instant,
    generation: u64,
    /// Started from the app's preview button: shown even if that cue is switched off.
    preview: bool,
}

/// Clock-driven Smart RGB indicator controller owned by the background daemon monitor loop.
pub struct IndicatorController {
    active_cue: Option<ActiveCue>,
    next_generation: u64,
    last_written: Option<StationHardwareFrame>,
    rf_connected: bool,
    live_audio: Option<ConfirmedAudioIndicators>,
    last_confirmed_slot: Option<(u8, u64)>,
    battery_tracker: BatteryCueTracker,
    packet_delay: Duration,
    /// Key table read from the station on this USB connection, for the automatic status keys.
    station_table: Option<StationButtonTable>,
}

impl Default for IndicatorController {
    fn default() -> Self {
        Self::new()
    }
}

impl IndicatorController {
    pub fn new() -> Self {
        Self::with_packet_delay(Duration::from_millis(4))
    }

    pub fn with_packet_delay(packet_delay: Duration) -> Self {
        Self {
            active_cue: None,
            next_generation: 0,
            last_written: None,
            rf_connected: false,
            live_audio: None,
            last_confirmed_slot: None,
            battery_tracker: BatteryCueTracker::default(),
            packet_delay,
            station_table: None,
        }
    }

    /// Use the station's latest key table (after a read, remap or restore) for the automatic
    /// status keys. A table that could not be read counts as unknown (factory table assumed).
    pub fn set_station_buttons(&mut self, buttons: Option<&StationButtonsState>) {
        self.station_table = buttons
            .filter(|b| b.supported && !b.records.is_empty())
            .map(|b| StationButtonTable::from_raw_records(b.records.clone()));
    }

    /// Keys lit by Mic is muted and Sidetone is on, resolved on the latest key table.
    pub fn status_keys(&self, lighting: &StationLightingConfig) -> StatusKeys {
        StatusKeys::resolve(&lighting.indicators, self.station_table.as_ref())
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.active_cue.map(|c| c.expires_at)
    }

    #[cfg(test)]
    pub fn active_cue(&self) -> Option<CueEvent> {
        self.active_cue.map(|c| c.event)
    }

    #[cfg(test)]
    pub fn active_generation(&self) -> Option<u64> {
        self.active_cue.map(|c| c.generation)
    }

    pub fn invalidate_hardware_cache(&mut self) {
        self.last_written = None;
    }

    pub fn current_frame(&self, lighting: &StationLightingConfig) -> StationHardwareFrame {
        render_hardware_frame(
            lighting,
            self.status_keys(lighting),
            self.live_audio,
            self.active_cue.map(|c| c.event),
        )
    }

    /// Synchronize the computed hardware frame to `dev`, issuing HID writes only when something
    /// changed compared to `last_written` (guaranteed zero writes when idle).
    pub fn sync_to_device<T: HidTransport>(
        &mut self,
        dev: &mut T,
        lighting: &StationLightingConfig,
    ) -> Result<bool, EngineError> {
        let target = self.current_frame(lighting);
        match apply_station_frame_diff(dev, self.last_written.as_ref(), &target, self.packet_delay)
        {
            Ok(written) => {
                self.last_written = Some(target);
                Ok(written)
            }
            Err(EngineError::Hid(HidError::Disconnected)) => {
                self.on_usb_disconnected();
                Err(EngineError::Hid(HidError::Disconnected))
            }
            Err(e) => {
                // Frame may have been half-written; force a clean full repaint next time.
                self.last_written = None;
                Err(e)
            }
        }
    }

    /// Trigger a brief 2-second cue if permitted by `lighting` and its priority beats or equals
    /// any currently active cue. Returns `true` if the active cue changed or was refreshed.
    pub fn trigger_cue(
        &mut self,
        event: CueEvent,
        lighting: &StationLightingConfig,
        now: Instant,
    ) -> bool {
        if self.active_cue.is_some_and(|c| now >= c.expires_at) {
            self.active_cue = None;
        }
        if !allows_cue(lighting, event.kind()) {
            return false;
        }
        // A key cue with no key to light would only hold the station awake for nothing.
        if self.status_keys(lighting).for_cue(event) == Some(None) {
            return false;
        }
        if let Some(current) = self.active_cue
            && !current.preview
            && event.priority() < current.event.priority()
        {
            return false;
        }
        self.start(event, now, false);
        true
    }

    /// Play `event` on the station for the usual 2 seconds because the user asked to preview it.
    /// Unlike `trigger_cue` it ignores whether the cue is enabled and what is already showing.
    pub fn preview_cue(&mut self, event: CueEvent, now: Instant) {
        self.start(event, now, true);
    }

    fn start(&mut self, event: CueEvent, now: Instant, preview: bool) {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.active_cue = Some(ActiveCue {
            event,
            expires_at: now + CUE_HOLD,
            generation: self.next_generation,
            preview,
        });
    }

    /// Reconcile an updated lighting configuration (e.g. brightness, colors, Stealth/Off toggle)
    /// without prematurely discarding a still-valid active cue. When the cue expires, `sync_to_device`
    /// restores the **latest** configured brightness, ring effect, and 6 key colors.
    pub fn on_config_updated(&mut self, lighting: &StationLightingConfig, now: Instant) {
        if self.active_cue.is_some_and(|c| now >= c.expires_at) {
            self.active_cue = None;
        }
        if let Some(active) = self.active_cue
            && !active.preview
            && !allows_cue(lighting, active.event.kind())
        {
            self.active_cue = None;
        }
    }

    /// Expire the active cue ONLY if its own deadline has elapsed at `now`.
    /// An earlier wakeup left over from a superseded cue never clears a newer cue.
    pub fn poll_expired(&mut self, now: Instant) -> bool {
        if self.active_cue.is_some_and(|c| now >= c.expires_at) {
            self.active_cue = None;
            true
        } else {
            false
        }
    }

    pub fn on_volume_changed(
        &mut self,
        percent: u8,
        lighting: &StationLightingConfig,
        now: Instant,
    ) -> bool {
        self.trigger_cue(CueEvent::Volume { percent }, lighting, now)
    }

    pub fn on_chat_mix_changed(
        &mut self,
        raw: u8,
        lighting: &StationLightingConfig,
        now: Instant,
    ) -> bool {
        if chat_mix_raw_to_step(raw).is_err() {
            return false;
        }
        self.trigger_cue(CueEvent::ChatMix { raw }, lighting, now)
    }

    /// Show the charge on the ring because the user asked ("Show battery on station" in the tray
    /// or a shortcut). No alert switch gates it.
    pub fn on_battery_check(
        &mut self,
        percent: u8,
        lighting: &StationLightingConfig,
        now: Instant,
    ) -> bool {
        self.trigger_cue(CueEvent::BatteryCheck { percent }, lighting, now)
    }

    pub fn on_battery_observed(
        &mut self,
        battery: BatteryInfo,
        lighting: &StationLightingConfig,
        now: Instant,
    ) -> bool {
        let Some(event) = self.battery_tracker.observe(battery) else {
            return false;
        };
        self.trigger_cue(event, lighting, now)
    }

    /// Observe confirmed live audio settings from the headset.
    /// First reading after connect/wake establishes the baseline (updating steady indicators in
    /// Normal mode without replaying brief cues); subsequent changes trigger brief key cues when
    /// steady keys are not active (Stealth or non-steady Normal).
    pub fn on_live_audio_confirmed(
        &mut self,
        audio: &GenericAudioSettings,
        lighting: &StationLightingConfig,
        now: Instant,
    ) {
        self.rf_connected = true;
        let next = ConfirmedAudioIndicators::from(audio);
        let prev = self.live_audio.replace(next);

        if let Some(prev) = prev
            && !lighting.steady_keys_active()
        {
            if next.mic_muted && !prev.mic_muted {
                self.trigger_cue(CueEvent::MicMuted, lighting, now);
            } else if !next.mic_muted
                && prev.mic_muted
                && matches!(self.active_cue.map(|c| c.event), Some(CueEvent::MicMuted))
            {
                self.active_cue = None;
            }

            if next.sidetone_enabled && !prev.sidetone_enabled {
                self.trigger_cue(CueEvent::SidetoneEnabled, lighting, now);
            } else if !next.sidetone_enabled
                && prev.sidetone_enabled
                && matches!(
                    self.active_cue.map(|c| c.event),
                    Some(CueEvent::SidetoneEnabled)
                )
            {
                self.active_cue = None;
            }
        }
    }

    /// Observe confirmed active onboard EQ slot from `ProfileSyncController`.
    /// First reading after connect/wake records baseline without flashing; subsequent confirmed
    /// slot changes trigger a brief flash in the selected slot's configured color.
    pub fn on_profile_confirmed(
        &mut self,
        cue: Option<ActiveProfileCue>,
        lighting: &StationLightingConfig,
        now: Instant,
    ) -> bool {
        let Some(cue) = cue else {
            self.last_confirmed_slot = None;
            return false;
        };
        let prev = self.last_confirmed_slot.replace((cue.slot, cue.change_seq));
        if let Some((prev_slot, prev_seq)) = prev
            && (prev_slot != cue.slot || prev_seq != cue.change_seq)
        {
            return self.trigger_cue(
                CueEvent::ProfileSelected {
                    slot: cue.slot,
                    color: cue.color,
                },
                lighting,
                now,
            );
        }
        false
    }

    /// Handle headset wireless RF loss while the USB base station stays connected.
    /// Clears live audio state immediately so stale mic-mute/sidetone never persist, resets
    /// slot/battery baselines so reconnect never replays stale cues, and triggers `RfDisconnect`
    /// only if wireless RF was previously connected.
    pub fn on_rf_disconnected(&mut self, lighting: &StationLightingConfig, now: Instant) -> bool {
        let was_connected = std::mem::replace(&mut self.rf_connected, false);
        self.live_audio = None;
        self.last_confirmed_slot = None;
        self.battery_tracker.reset();
        if matches!(
            self.active_cue.map(|c| c.event),
            Some(CueEvent::MicMuted | CueEvent::SidetoneEnabled)
        ) {
            self.active_cue = None;
        }
        if was_connected {
            self.trigger_cue(CueEvent::RfDisconnect, lighting, now)
        } else {
            false
        }
    }

    /// Handle USB base station disconnect, restart pause, or I/O reset.
    /// Clears all transient state and cached hardware writes without issuing any HID writes.
    /// The key table is read again on the next connection.
    pub fn on_usb_disconnected(&mut self) {
        self.active_cue = None;
        self.last_written = None;
        self.rf_connected = false;
        self.live_audio = None;
        self.last_confirmed_slot = None;
        self.battery_tracker.reset();
        self.station_table = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buttons::StationGesture;
    use crate::config::{DEFAULT_SLOT_COLORS, FACTORY_BUTTON_COLORS, RingLightMode};
    use crate::protocol::{
        BUTTON_OFF_RGB, CMD_FRAME_LIGHT, CMD_LED_BRIGHTNESS, CMD_LIGHTING_PRESET, REPORT_LEN,
        STATION_PROFILE_BUTTONS, STATION_PROFILE_RING, SUB_FRAME_LIGHT_CONFIG,
        SUB_FRAME_LIGHT_DATA, SUB_LED_BRIGHTNESS_SET, SUB_LIGHTING_PRESET_SET,
        brightness_percent_to_raw,
    };

    #[derive(Default)]
    struct FakeStationTransport {
        writes: Vec<[u8; REPORT_LEN]>,
        disconnect_next: bool,
    }

    impl FakeStationTransport {
        fn clear(&mut self) {
            self.writes.clear();
        }

        fn last_brightness_raw(&self) -> Option<u8> {
            self.writes
                .iter()
                .rev()
                .find(|p| p[0] == CMD_LED_BRIGHTNESS && p[1] == SUB_LED_BRIGHTNESS_SET)
                .map(|p| p[4])
        }

        fn last_button_wire_colors(&self) -> Option<[[u8; 3]; STATION_BUTTON_COUNT]> {
            // Find the last Profile 2 config header followed by its data packet.
            let mut last = None;
            for pair in self.writes.windows(2) {
                let (cfg, data) = (&pair[0], &pair[1]);
                let profile = u16::from_le_bytes([cfg[5], cfg[6]]);
                if cfg[0] == CMD_FRAME_LIGHT
                    && cfg[1] == SUB_FRAME_LIGHT_CONFIG
                    && profile == STATION_PROFILE_BUTTONS
                    && data[0] == CMD_FRAME_LIGHT
                    && data[1] == SUB_FRAME_LIGHT_DATA
                {
                    let mut out = [[0u8; 3]; STATION_BUTTON_COUNT];
                    for (i, slot) in out.iter_mut().enumerate() {
                        let off = 4 + i * 3;
                        *slot = [data[off], data[off + 1], data[off + 2]];
                    }
                    last = Some(out);
                }
            }
            last
        }

        fn wrote_ring(&self) -> bool {
            self.writes.iter().any(|p| {
                p[0] == CMD_LIGHTING_PRESET
                    && p[1] == SUB_LIGHTING_PRESET_SET
                    && u16::from_le_bytes([p[2], p[3]]) == STATION_PROFILE_RING
            })
        }

        fn wrote_buttons(&self) -> bool {
            self.writes.iter().any(|p| {
                p[0] == CMD_LIGHTING_PRESET
                    && p[1] == SUB_LIGHTING_PRESET_SET
                    && u16::from_le_bytes([p[2], p[3]]) == STATION_PROFILE_BUTTONS
            })
        }
    }

    impl HidTransport for FakeStationTransport {
        fn transact(
            &mut self,
            _request: &[u8; REPORT_LEN],
            _expected_report: u8,
            _expected_sub: u8,
            _timeout_ms: u32,
        ) -> Result<[u8; REPORT_LEN], HidError> {
            Err(HidError::Timeout { op: "unused" })
        }

        fn write_and_wait_ack(
            &mut self,
            request: &[u8; REPORT_LEN],
            _timeout_ms: u32,
        ) -> Result<(), HidError> {
            if self.disconnect_next {
                return Err(HidError::Disconnected);
            }
            self.writes.push(*request);
            Ok(())
        }

        fn take_battery_notification(&mut self) -> Option<BatteryInfo> {
            None
        }
        fn discard_audio_notifications(&mut self) {}
        fn discard_eq_notifications(&mut self) {}
        fn take_rf_disconnect(&mut self) -> bool {
            false
        }
    }

    fn sample_audio(mic_muted: bool, sidetone_enabled: bool, playback_unmuted: bool) -> GenericAudioSettings {
        GenericAudioSettings {
            features_l: 0,
            features_h: 0,
            microphone_muted: mic_muted,
            microphone_level: 10,
            microphone_polar_pattern: 0,
            global_filter_high_pass: false,
            global_filter_low_pass: false,
            sidetone_enabled,
            sidetone_level: 8,
            balance_enabled: false,
            balance_level: 0,
            chat_mix_level: 128,
            playback_unmuted,
            playback_level: 12,
            playback_eq_index: 1,
            microphone_eq_index: 0,
            playback_eq_step: 1,
            microphone_eq_step: 1,
            playback_total_onboard_eq: 3,
            microphone_total_onboard_eq: 0,
            playback_total_bands: 10,
            microphone_total_bands: 0,
            reverse_mute_lighting: false,
        }
    }

    #[test]
    fn representative_ring_and_mix_and_slot_and_mute_frames_are_accurate() {
        // Volume & Battery proportional ring at 0%, 50%, 100%.
        let count_lit = |frame: &[[u8; 3]; STATION_RING_LED_COUNT]| {
            frame.iter().filter(|rgb| **rgb != [0, 0, 0]).count()
        };
        assert_eq!(count_lit(&volume_ring_srgb([255, 0, 0], 0)), 0);
        assert_eq!(count_lit(&volume_ring_srgb([255, 0, 0], 50)), 11);
        assert_eq!(count_lit(&volume_ring_srgb([255, 0, 0], 100)), 21);

        assert_eq!(count_lit(&battery_ring_srgb(0)), 0);
        assert_eq!(count_lit(&battery_ring_srgb(50)), 11);
        assert_eq!(count_lit(&battery_ring_srgb(100)), 21);
        assert_eq!(battery_ring_srgb(50)[0], COLOR_BATTERY_OK);
        assert_eq!(battery_ring_srgb(50)[10], COLOR_BATTERY_OK);
        assert_eq!(battery_ring_srgb(50)[11], [0, 0, 0]);

        // Game/Chat mix: center 128 is unambiguously LED 0 only; Game and Chat use opposing halves.
        let center = chat_mix_ring_srgb(128);
        assert_eq!(count_lit(&center), 1);
        assert_eq!(center[0], COLOR_MIX_CENTER);
        assert!(center[1..].iter().all(|rgb| *rgb == [0, 0, 0]));

        let full_game = chat_mix_ring_srgb(123);
        assert_eq!(count_lit(&full_game), 10);
        assert_eq!(full_game[0], [0, 0, 0]);
        assert!(full_game[1..=10].iter().all(|rgb| *rgb == [0, 0, 0]));
        assert!(full_game[11..=20].iter().all(|rgb| *rgb == COLOR_MIX_GAME));

        let full_chat = chat_mix_ring_srgb(133);
        assert_eq!(count_lit(&full_chat), 10);
        assert_eq!(full_chat[0], [0, 0, 0]);
        assert!(full_chat[1..=10].iter().all(|rgb| *rgb == COLOR_MIX_CHAT));
        assert!(full_chat[11..=20].iter().all(|rgb| *rgb == [0, 0, 0]));

        // Intermediate steps (-1 and +1) light 2 LEDs on opposite sides of LED 0.
        let game_1 = chat_mix_ring_srgb(127);
        assert_eq!(count_lit(&game_1), 2);
        assert_eq!(game_1[20], COLOR_MIX_GAME);
        assert_eq!(game_1[19], COLOR_MIX_GAME);
        let chat_1 = chat_mix_ring_srgb(129);
        assert_eq!(count_lit(&chat_1), 2);
        assert_eq!(chat_1[1], COLOR_MIX_CHAT);
        assert_eq!(chat_1[2], COLOR_MIX_CHAT);

        // All three slot colors generate valid, gamma-converted, within-limit frames.
        for (idx, slot_color) in DEFAULT_SLOT_COLORS.iter().enumerate() {
            let (frames, speed) = profile_flash_frames_srgb(*slot_color);
            assert!((1..=255).contains(&frames.len()));
            assert!(speed > 0);
            assert_eq!(frames[0][0], *slot_color);
            let hw = render_hardware_frame(
                &StationLightingConfig::default(),
                StatusKeys::default(),
                None,
                Some(CueEvent::ProfileSelected {
                    slot: idx as u8 + 1,
                    color: *slot_color,
                }),
            );
            assert_eq!(hw.ring_frames[0][0], srgb_to_linear_led(*slot_color));
        }

        // Distinct Mic mute vs Playback mute, and Sidetone restoring user's own color.
        let mut lights = StationLightingConfig::default();
        lights.button_colors[2] = [10, 200, 180]; // User's custom color on Key 3
        lights.button_colors[3] = [40, 80, 220]; // User's custom color on Key 4
        lights.indicators.mic_mute = true;
        lights.indicators.sidetone = true;
        lights.indicators.steady_in_normal = true;
        // The user put the mic light on Key 4 (Playback mute on a factory station).
        lights.indicators.choose_mic_mute_key(4);
        let keys = StatusKeys::resolve(&lights.indicators, None);

        // Playback muted (`playback_unmuted = false`), mic live (`mic_muted = false`): NO red mic key!
        let playback_muted_only = ConfirmedAudioIndicators::from(&sample_audio(false, false, false));
        let btns = compose_button_colors(&lights, keys, Some(playback_muted_only), None);
        assert_eq!(btns[3], [40, 80, 220], "playback mute must never trigger red mic key");
        assert_eq!(btns[2], [10, 200, 180]);

        // Mic muted (`mic_muted = true`) + sidetone active (`sidetone_enabled = true`):
        let mic_and_sidetone = ConfirmedAudioIndicators::from(&sample_audio(true, true, true));
        let btns_active = compose_button_colors(&lights, keys, Some(mic_and_sidetone), None);
        assert_eq!(btns_active[3], COLOR_MIC_MUTE);
        assert_eq!(btns_active[2], COLOR_SIDETONE);

        // Sidetone turns off -> restores exact user color on Key 3 while Key 4 stays red!
        let mic_only = ConfirmedAudioIndicators::from(&sample_audio(true, false, true));
        let btns_restored = compose_button_colors(&lights, keys, Some(mic_only), None);
        assert_eq!(btns_restored[3], COLOR_MIC_MUTE);
        assert_eq!(btns_restored[2], [10, 200, 180]);

        // Stale / unknown audio (`None`): NEVER shows confirmed red mute or purple sidetone!
        let btns_stale = compose_button_colors(&lights, keys, None, None);
        assert_eq!(btns_stale[3], [40, 80, 220]);
        assert_eq!(btns_stale[2], [10, 200, 180]);
    }

    #[test]
    fn all_off_disabled_cues_and_stealth_return_preserve_button_off_sentinel_without_leakage() {
        let mut dev = FakeStationTransport::default();
        let mut ctrl = IndicatorController::with_packet_delay(Duration::ZERO);
        let t0 = Instant::now();

        // 1. All-off (`all_lights_enabled = false, stealth_mode = false, volume_display = false`):
        // Even if indicator flags are true, all lighting stays completely off and cues are rejected.
        let mut all_off = StationLightingConfig::default();
        all_off.set_all_off_mode();
        all_off.volume_display = false;
        all_off.indicators.mic_mute = true;
        all_off.indicators.chat_mix = true;
        all_off.indicators.low_battery = true;
        all_off.indicators.rf_disconnect = true;
        let saved_all_off = all_off.clone();

        ctrl.sync_to_device(&mut dev, &all_off).unwrap();
        assert_eq!(dev.last_brightness_raw(), Some(0));
        assert_eq!(dev.last_button_wire_colors(), Some([BUTTON_OFF_RGB; 6]));
        dev.clear();

        assert!(!ctrl.on_volume_changed(50, &all_off, t0));
        assert!(!ctrl.on_chat_mix_changed(125, &all_off, t0));
        assert!(!ctrl.trigger_cue(CueEvent::LowBattery { percent: 10 }, &all_off, t0));
        assert!(!ctrl.sync_to_device(&mut dev, &all_off).unwrap());
        assert!(dev.writes.is_empty(), "all-off must issue zero writes");
        assert_eq!(all_off, saved_all_off, "status must never mutate saved lighting config");

        // 2. Stealth mode: stays dark at rest with ZERO persistent light leakage even when mic is muted!
        let mut stealth = StationLightingConfig::default();
        stealth.set_stealth_mode();
        stealth.brightness = 70;
        stealth.volume_display = false; // opt-in
        stealth.indicators.mic_mute = true;
        stealth.indicators.sidetone = true;
        stealth.indicators.steady_in_normal = true; // must be ignored in Stealth!
        stealth.indicators.chat_mix = true;

        ctrl.on_config_updated(&stealth, t0);
        // Baseline confirmed audio with mic muted + sidetone on -> NO steady leakage in Stealth!
        ctrl.on_live_audio_confirmed(&sample_audio(true, true, true), &stealth, t0);
        let frame_rest = ctrl.current_frame(&stealth);
        assert_eq!(frame_rest.brightness, 0);
        assert_eq!(frame_rest.button_colors, [[0, 0, 0]; 6]);

        // Unmute then mute again -> triggers 2-second brief red key cue ONLY on the mic key
        // (automatic: factory Key 1, Mic gain), other 5 keys off.
        ctrl.on_live_audio_confirmed(&sample_audio(false, false, true), &stealth, t0);
        ctrl.on_live_audio_confirmed(&sample_audio(true, false, true), &stealth, t0);
        assert_eq!(ctrl.active_cue(), Some(CueEvent::MicMuted));
        dev.clear();
        assert!(ctrl.sync_to_device(&mut dev, &stealth).unwrap());
        assert_eq!(dev.last_brightness_raw(), Some(brightness_percent_to_raw(70)));
        let wire_btns = dev.last_button_wire_colors().unwrap();
        assert_eq!(
            wire_btns[0],
            srgb_to_linear_led(dim_key_srgb(COLOR_MIC_MUTE, 70))
        );
        for i in [1, 2, 3, 4, 5] {
            assert_eq!(wire_btns[i], BUTTON_OFF_RGB, "unused Stealth key {i} must stay dark");
        }
        // Check brightness was written AFTER button frames when waking from dark (no flash!).
        let last_br_idx = dev
            .writes
            .iter()
            .rposition(|p| p[0] == CMD_LED_BRIGHTNESS)
            .unwrap();
        let last_btn_commit = dev
            .writes
            .iter()
            .rposition(|p| p[0] == CMD_LIGHTING_PRESET)
            .unwrap();
        assert!(
            last_br_idx > last_btn_commit,
            "waking from Stealth must upload frames before raising brightness"
        );

        // Before 2s: still active. At 2s: returns cleanly to complete darkness!
        assert!(!ctrl.poll_expired(t0 + Duration::from_millis(1999)));
        assert!(ctrl.poll_expired(t0 + CUE_HOLD));
        dev.clear();
        assert!(ctrl.sync_to_device(&mut dev, &stealth).unwrap());
        assert_eq!(dev.last_brightness_raw(), Some(0));
        assert_eq!(dev.last_button_wire_colors(), Some([BUTTON_OFF_RGB; 6]));
        // Returning to dark sets brightness 0 FIRST.
        assert_eq!(dev.writes[0][0], CMD_LED_BRIGHTNESS);
        assert_eq!(dev.writes[0][4], 0);

        // Idle after Stealth return: zero writes!
        dev.clear();
        assert!(!ctrl.sync_to_device(&mut dev, &stealth).unwrap());
        assert!(dev.writes.is_empty());
    }

    #[test]
    fn overlapping_cues_priority_coalescence_expired_timer_and_edit_during_cue() {
        let mut dev = FakeStationTransport::default();
        let mut ctrl = IndicatorController::with_packet_delay(Duration::ZERO);
        let mut lights = StationLightingConfig {
            brightness: 50,
            ring_mode: RingLightMode::Solid,
            ring_color: [255, 0, 0],
            ..Default::default()
        };
        lights.indicators.chat_mix = true;
        lights.indicators.low_battery = true;
        lights.indicators.charging_complete = true;
        lights.indicators.rf_disconnect = true;

        let t0 = Instant::now();
        assert!(ctrl.sync_to_device(&mut dev, &lights).unwrap());
        // Idle sync writes 0 packets.
        dev.clear();
        assert!(!ctrl.sync_to_device(&mut dev, &lights).unwrap());
        assert!(dev.writes.is_empty());

        // Rapidly repeated volume changes coalesce deadline, skip duplicate writes, and never touch buttons.
        assert!(ctrl.on_volume_changed(40, &lights, t0));
        let gen1 = ctrl.active_generation().unwrap();
        let deadline1 = ctrl.next_deadline().unwrap();
        dev.clear();
        assert!(ctrl.sync_to_device(&mut dev, &lights).unwrap());
        assert!(dev.wrote_ring());
        assert!(!dev.wrote_buttons(), "ring cue must not unnecessarily rewrite buttons");

        let t1 = t0 + Duration::from_millis(400);
        assert!(ctrl.on_volume_changed(55, &lights, t1));
        assert!(ctrl.active_generation().unwrap() > gen1);
        assert!(ctrl.sync_to_device(&mut dev, &lights).unwrap());

        // Identical volume value extends deadline with ZERO HID writes.
        let t2 = t0 + Duration::from_millis(900);
        dev.clear();
        assert!(ctrl.on_volume_changed(55, &lights, t2));
        assert!(!ctrl.sync_to_device(&mut dev, &lights).unwrap());
        assert!(dev.writes.is_empty(), "identical repeated volume must skip wire write");

        // Old deadline from first event (deadline1 = t0 + 2s) MUST NOT erase the newer cue (t2 + 2s)!
        assert!(!ctrl.poll_expired(deadline1));
        assert_eq!(ctrl.active_cue(), Some(CueEvent::Volume { percent: 55 }));

        // Lower-priority ChargingComplete (prio 1) does NOT interrupt active Volume (prio 3).
        assert!(!ctrl.trigger_cue(CueEvent::ChargingComplete, &lights, deadline1));
        assert_eq!(ctrl.active_cue(), Some(CueEvent::Volume { percent: 55 }));

        // Equal-priority ChatMix (prio 3) replaces Volume with a fresh 2s deadline.
        let t3 = t0 + Duration::from_millis(2200);
        assert!(ctrl.on_chat_mix_changed(125, &lights, t3));
        assert_eq!(ctrl.active_cue(), Some(CueEvent::ChatMix { raw: 125 }));

        // Higher-priority LowBattery (prio 4) interrupts ChatMix (prio 3).
        let t4 = t0 + Duration::from_millis(2500);
        assert!(ctrl.trigger_cue(CueEvent::LowBattery { percent: 14 }, &lights, t4));
        assert_eq!(ctrl.active_cue(), Some(CueEvent::LowBattery { percent: 14 }));

        // Brightness, ring effect, AND button color edited DURING the active cue!
        let t5 = t0 + Duration::from_millis(3000);
        lights.brightness = 85;
        lights.ring_mode = RingLightMode::Wave;
        lights.button_colors[0] = [0, 255, 70];
        ctrl.on_config_updated(&lights, t5);
        assert_eq!(
            ctrl.active_cue(),
            Some(CueEvent::LowBattery { percent: 14 }),
            "valid cue stays active across brightness/color edit"
        );

        // Delayed restoration (well past t4 + 2s) restores the LATEST 85% brightness, Wave ring,
        // and updated button color — never the stale pre-cue 50% Solid config!
        let t_restore = t4 + Duration::from_secs(5);
        assert!(ctrl.poll_expired(t_restore));
        dev.clear();
        assert!(ctrl.sync_to_device(&mut dev, &lights).unwrap());
        assert_eq!(dev.last_brightness_raw(), Some(brightness_percent_to_raw(85)));
        let restored = ctrl.current_frame(&lights);
        assert_eq!(restored.brightness, 85);
        assert_eq!(restored.ring_frames.len(), STATION_RING_LED_COUNT); // Wave = 21 frames
        assert_eq!(restored.button_colors[0], dim_key_srgb([0, 255, 70], 85));
        assert_eq!(
            dev.last_button_wire_colors().unwrap()[0],
            srgb_to_linear_led(dim_key_srgb([0, 255, 70], 85))
        );

        // Idle after delayed restoration: zero writes.
        dev.clear();
        assert!(!ctrl.sync_to_device(&mut dev, &lights).unwrap());
        assert!(dev.writes.is_empty());
    }

    #[test]
    fn sleep_rf_loss_usb_loss_and_reconnect_never_replay_stale_events() {
        let mut dev = FakeStationTransport::default();
        let mut ctrl = IndicatorController::with_packet_delay(Duration::ZERO);
        let mut lights = StationLightingConfig::default();
        lights.indicators.mic_mute = true;
        lights.indicators.steady_in_normal = true;
        lights.indicators.profile_switch = true;
        lights.indicators.low_battery = true;
        lights.indicators.rf_disconnect = true;

        let t0 = Instant::now();
        // Initial connect: headset live, slot 1, mic muted, battery 12% (not charging).
        // Baseline must NOT fire ProfileSelected or LowBattery, but steady Mic mute IS confirmed live.
        ctrl.on_live_audio_confirmed(&sample_audio(true, false, true), &lights, t0);
        assert!(!ctrl.on_profile_confirmed(
            Some(ActiveProfileCue {
                slot: 1,
                color: DEFAULT_SLOT_COLORS[0],
                change_seq: 1,
            }),
            &lights,
            t0
        ));
        assert!(!ctrl.on_battery_observed(
            BatteryInfo {
                charging: false,
                percent: 12,
            },
            &lights,
            t0
        ));
        assert_eq!(ctrl.active_cue(), None);
        assert_eq!(
            ctrl.current_frame(&lights).button_colors[0],
            dim_key_srgb(COLOR_MIC_MUTE, lights.brightness)
        );

        // Confirmed physical switch to slot 2 DOES trigger ProfileSelected flash in slot 2 color!
        let t1 = t0 + Duration::from_secs(1);
        assert!(ctrl.on_profile_confirmed(
            Some(ActiveProfileCue {
                slot: 2,
                color: DEFAULT_SLOT_COLORS[1],
                change_seq: 2,
            }),
            &lights,
            t1
        ));
        assert_eq!(
            ctrl.active_cue(),
            Some(CueEvent::ProfileSelected {
                slot: 2,
                color: DEFAULT_SLOT_COLORS[1]
            })
        );

        // RF link drops (headset sleeps/out of range) while USB station stays connected:
        // - Stale red mic mute immediately clears to user's factory color.
        // - RfDisconnect (prio 5) preempts ProfileSelected (prio 3) on the USB station.
        let t2 = t1 + Duration::from_millis(500);
        assert!(ctrl.on_rf_disconnected(&lights, t2));
        assert_eq!(ctrl.active_cue(), Some(CueEvent::RfDisconnect));
        let rf_frame = ctrl.current_frame(&lights);
        assert_eq!(
            rf_frame.button_colors[0],
            dim_key_srgb(FACTORY_BUTTON_COLORS[0], lights.brightness),
            "stale mic mute must clear immediately on RF disconnect"
        );
        assert!(ctrl.sync_to_device(&mut dev, &lights).unwrap());

        // Second RF disconnect while already disconnected must NOT re-trigger RfDisconnect.
        assert!(!ctrl.on_rf_disconnected(&lights, t2 + Duration::from_secs(3)));

        // Reconnect after sleep at slot 3 and battery 11% -> baseline only, NO stale cue replay!
        let t3 = t2 + Duration::from_secs(10);
        ctrl.poll_expired(t3);
        ctrl.on_live_audio_confirmed(&sample_audio(false, false, true), &lights, t3);
        assert!(!ctrl.on_profile_confirmed(
            Some(ActiveProfileCue {
                slot: 3,
                color: DEFAULT_SLOT_COLORS[2],
                change_seq: 3,
            }),
            &lights,
            t3
        ));
        assert!(!ctrl.on_battery_observed(
            BatteryInfo {
                charging: false,
                percent: 11,
            },
            &lights,
            t3
        ));
        assert_eq!(ctrl.active_cue(), None);

        // USB disconnect during sync returns Disconnected and clears all transient state cleanly.
        dev.disconnect_next = true;
        ctrl.on_volume_changed(80, &lights, t3);
        assert!(matches!(
            ctrl.sync_to_device(&mut dev, &lights),
            Err(EngineError::Hid(HidError::Disconnected))
        ));
        assert_eq!(ctrl.active_cue(), None);
        assert_eq!(ctrl.next_deadline(), None);
    }

    #[test]
    fn battery_tracker_handles_both_directions_repeated_values_and_charging_transitions() {
        let mut tracker = BatteryCueTracker::default();

        // Initial connect at 50% (not charging): baseline only.
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 50
            }),
            None
        );
        // At exactly 15%: still not below 15%.
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 15
            }),
            None
        );
        // Drops below 15% (14%, not charging) -> fires LowBattery ONCE!
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 14
            }),
            Some(CueEvent::LowBattery { percent: 14 })
        );
        // Repeated identical or lower values do NOT repeat.
        for p in [14, 14, 13, 10] {
            assert_eq!(
                tracker.observe(BatteryInfo {
                    charging: false,
                    percent: p
                }),
                None
            );
        }
        // Plug in charger while low -> no low-battery repeat, charges back across 15% upward!
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 10
            }),
            None
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 15
            }),
            None
        );
        // Unplug at 16% and drop below 15% again -> fires LowBattery again!
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 16
            }),
            None
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 14
            }),
            Some(CueEvent::LowBattery { percent: 14 })
        );

        // Charging to 100%: genuine transition from charging < 100% -> 100% fires ChargingComplete ONCE!
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 85
            }),
            None
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 99
            }),
            None
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 100
            }),
            Some(CueEvent::ChargingComplete)
        );
        // Repeated 100% (charging or unplugged) does NOT repeat.
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 100
            }),
            None
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 100
            }),
            None
        );

        // Fresh connection already at 100% must NEVER fire ChargingComplete!
        tracker.reset();
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 100
            }),
            None
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 100
            }),
            None
        );
        // Fresh connection already at 10% charging -> unplugging at 10% does NOT false-trigger if
        // already below threshold at connect, OR wait: verify charging while < 15% never fires!
        tracker.reset();
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 20
            }),
            None
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: true,
                percent: 12
            }),
            None,
            "must never fire low battery while charging"
        );
        assert_eq!(
            tracker.observe(BatteryInfo {
                charging: false,
                percent: 12
            }),
            Some(CueEvent::LowBattery { percent: 12 }),
            "unplugging below 15% fires once"
        );
    }

    #[test]
    fn key_colors_follow_the_brightness_slider_like_the_ring() {
        let mut lights = StationLightingConfig::default();
        lights.set_normal_mode();
        lights.button_colors[0] = [255, 0, 0];
        lights.brightness = 100;
        let keys = StatusKeys::default();
        assert_eq!(render_hardware_frame(&lights, keys, None, None).button_colors[0], [255, 0, 0]);

        // The ring dims in hardware; keys are scaled so they emit the same share of light.
        lights.brightness = 50;
        let half = render_hardware_frame(&lights, keys, None, None);
        assert_eq!(half.brightness, 50);
        let wire = srgb_to_linear_led(half.button_colors[0])[0] as f32;
        assert!((wire - 127.5).abs() <= 2.0, "50% key emits half the light, got {wire}");

        lights.brightness = 10;
        let dim = render_hardware_frame(&lights, keys, None, None).button_colors[0];
        assert!(dim[0] < half.button_colors[0][0] && dim[0] > 0);
        // A switched-off key stays off at any brightness.
        assert_eq!(dim_key_srgb([0, 0, 0], 40), [0, 0, 0]);
    }

    #[test]
    fn previews_play_disabled_cues_and_survive_config_updates_until_they_expire() {
        let mut lights = StationLightingConfig::default();
        lights.set_all_off_mode();
        lights.indicators.low_battery = false;
        let t0 = Instant::now();
        let mut ctrl = IndicatorController::with_packet_delay(Duration::ZERO);

        // A real cue that is switched off never shows...
        assert!(!ctrl.trigger_cue(CueEvent::LowBattery { percent: 12 }, &lights, t0));
        // ...but the user's preview does, even with the lights off.
        ctrl.preview_cue(CueEvent::LowBattery { percent: 12 }, t0);
        assert_eq!(ctrl.active_cue(), Some(CueEvent::LowBattery { percent: 12 }));
        let frame = ctrl.current_frame(&lights);
        assert!(frame.brightness > 0, "a preview must be visible on a dark station");

        ctrl.on_config_updated(&lights, t0 + Duration::from_millis(500));
        assert!(ctrl.active_cue().is_some(), "config sync must not cancel a preview");

        // Any real cue may replace a preview, whatever its priority.
        lights.set_stealth_mode();
        lights.indicators.charging_complete = true;
        assert!(ctrl.trigger_cue(CueEvent::ChargingComplete, &lights, t0 + Duration::from_secs(1)));
        assert_eq!(ctrl.active_cue(), Some(CueEvent::ChargingComplete));

        ctrl.preview_cue(CueEvent::MicMuted, t0 + Duration::from_secs(1));
        assert!(!ctrl.poll_expired(t0 + Duration::from_millis(2500)));
        assert!(ctrl.poll_expired(t0 + Duration::from_secs(3)));
        assert_eq!(ctrl.active_cue(), None);
    }

    // ---- WP-E: Station alerts and defaults ----

    /// The factory key table with `changes` applied.
    fn table_with(changes: &[(u8, StationGesture, StationAction)]) -> StationButtonTable {
        let mut table = StationButtonTable::factory_default();
        for &(key, gesture, action) in changes {
            table.set(key, gesture, action).unwrap();
        }
        table
    }

    fn buttons_state(table: &StationButtonTable) -> StationButtonsState {
        StationButtonsState {
            supported: true,
            records: table.to_raw_records(),
            backup: None,
            error: None,
        }
    }

    #[test]
    fn automatic_status_keys_follow_the_station_key_table() {
        use MediaDacAction as M;
        use StationGesture::{DoubleTap, Hold, Tap};
        let ind = SmartIndicatorsConfig::default();
        let resolve = |table: Option<&StationButtonTable>| StatusKeys::resolve(&ind, table);

        // Factory station: no key mutes the mic, so the Mic gain key (Key 1) shows it; the
        // sidetone key is Key 3. Until the station's table is read, the factory one is assumed.
        let factory = StatusKeys {
            mic_mute: Some(0),
            sidetone: Some(2),
        };
        assert_eq!(resolve(Some(&StationButtonTable::factory_default())), factory);
        assert_eq!(resolve(None), factory);

        // Remapped: a Mic mute key wins over the Mic gain key, sidetone follows its toggle.
        let remapped = table_with(&[
            (5, Hold, StationAction::MediaDac(M::MicMute)),
            (3, Tap, StationAction::MediaDac(M::EqSelectPage)),
            (3, Hold, StationAction::None),
            (6, DoubleTap, StationAction::MediaDac(M::SidetoneToggle)),
        ]);
        assert_eq!(
            resolve(Some(&remapped)),
            StatusKeys {
                mic_mute: Some(4),
                sidetone: Some(5),
            }
        );

        // No mic or sidetone action on any key: nothing to light.
        let none = table_with(&[
            (1, Tap, StationAction::MediaDac(M::PlaybackMute)),
            (3, Tap, StationAction::None),
            (3, Hold, StationAction::None),
        ]);
        assert_eq!(resolve(Some(&none)), StatusKeys::default());
    }

    #[test]
    fn a_stored_1_1_0_default_key_counts_as_automatic_unless_it_has_a_mic_action() {
        use MediaDacAction as M;
        use StationGesture::{Hold, Tap};
        // A 1.1.0 file stores mic key 4 and sidetone key 3 that the user never picked.
        let legacy = SmartIndicatorsConfig {
            mic_mute_key: 4,
            sidetone_key: 3,
            ..SmartIndicatorsConfig::default()
        };
        let factory = StationButtonTable::factory_default();
        // Factory Key 4 is Playback mute: the mic light goes to the Mic gain key (Key 1).
        assert_eq!(
            StatusKeys::resolve(&legacy, Some(&factory)),
            StatusKeys {
                mic_mute: Some(0),
                sidetone: Some(2),
            }
        );
        assert_eq!(status_key_setting(StatusAlert::MicMute, &legacy, Some(&factory)), None);
        assert_eq!(status_key_setting(StatusAlert::Sidetone, &legacy, Some(&factory)), Some(3));

        // Key 4 with a mic action keeps the light, although Key 1 still has Mic gain.
        let mic_on_4 = table_with(&[(4, Tap, StationAction::MediaDac(M::MicVolumeUp))]);
        assert_eq!(StatusKeys::resolve(&legacy, Some(&mic_on_4)).mic_mute, Some(3));
        assert_eq!(status_key_setting(StatusAlert::MicMute, &legacy, Some(&mic_on_4)), Some(4));
        // Key 3 without a sidetone action: the light follows the sidetone toggle elsewhere.
        let sidetone_moved = table_with(&[
            (3, Tap, StationAction::MediaDac(M::EqSelectPage)),
            (3, Hold, StationAction::None),
            (6, Hold, StationAction::MediaDac(M::SidetoneToggle)),
        ]);
        assert_eq!(StatusKeys::resolve(&legacy, Some(&sidetone_moved)).sidetone, Some(5));

        // A key the user picks wins over the key actions, Playback mute key included.
        let mut chosen = legacy;
        chosen.choose_mic_mute_key(4);
        chosen.choose_sidetone_key(2);
        let picked = StatusKeys {
            mic_mute: Some(3),
            sidetone: Some(1),
        };
        assert_eq!(StatusKeys::resolve(&chosen, Some(&factory)), picked);
        assert_eq!(StatusKeys::resolve(&chosen, Some(&sidetone_moved)), picked);
        assert_eq!(status_key_setting(StatusAlert::MicMute, &chosen, Some(&factory)), Some(4));
    }

    #[test]
    fn the_daemon_moves_the_mic_light_when_the_station_keys_change() {
        use MediaDacAction as M;
        use StationGesture::Tap;
        let mut ctrl = IndicatorController::with_packet_delay(Duration::ZERO);
        let lights = StationLightingConfig::default();
        let red = dim_key_srgb(COLOR_MIC_MUTE, lights.brightness);
        let t0 = Instant::now();
        ctrl.set_station_buttons(Some(&buttons_state(&StationButtonTable::factory_default())));
        ctrl.on_live_audio_confirmed(&sample_audio(true, false, true), &lights, t0);
        assert_eq!(ctrl.current_frame(&lights).button_colors[0], red);

        // Mic mute is mapped to Key 5: the steady light moves there, Key 1 gets its color back.
        let on_5 = table_with(&[(5, Tap, StationAction::MediaDac(M::MicMute))]);
        ctrl.set_station_buttons(Some(&buttons_state(&on_5)));
        let frame = ctrl.current_frame(&lights);
        assert_eq!(frame.button_colors[4], red);
        assert_eq!(
            frame.button_colors[0],
            dim_key_srgb(FACTORY_BUTTON_COLORS[0], lights.brightness)
        );

        // A table the station could not report counts as the factory one.
        ctrl.set_station_buttons(Some(&StationButtonsState {
            supported: false,
            records: Vec::new(),
            backup: None,
            error: Some("old firmware".to_owned()),
        }));
        assert_eq!(ctrl.current_frame(&lights).button_colors[0], red);

        // No mic action on any key: neither the steady light nor the Stealth cue has a key.
        let no_mic = table_with(&[(1, Tap, StationAction::MediaDac(M::PlaybackMute))]);
        ctrl.set_station_buttons(Some(&buttons_state(&no_mic)));
        assert!(ctrl.current_frame(&lights).button_colors.iter().all(|c| *c != red));
        let mut stealth = lights.clone();
        stealth.set_stealth_mode();
        assert!(!ctrl.trigger_cue(CueEvent::MicMuted, &stealth, t0));
        ctrl.set_station_buttons(Some(&buttons_state(&on_5)));
        assert!(ctrl.trigger_cue(CueEvent::MicMuted, &stealth, t0));

        // A new USB connection reads the table again; until then the factory table applies.
        ctrl.set_station_buttons(Some(&buttons_state(&no_mic)));
        ctrl.on_usb_disconnected();
        assert_eq!(ctrl.status_keys(&lights).mic_mute, Some(0));
    }

    #[test]
    fn showing_the_battery_is_an_action_that_needs_no_alert_switch() {
        let t0 = Instant::now();
        let mut lights = StationLightingConfig::default();
        assert!(!lights.indicators.battery_check);
        let modes: [fn(&mut StationLightingConfig); 3] = [
            StationLightingConfig::set_normal_mode,
            StationLightingConfig::set_stealth_mode,
            StationLightingConfig::set_all_off_mode,
        ];
        for set_mode in modes {
            set_mode(&mut lights);
            assert!(allows_cue(&lights, CueKind::BatteryCheck), "{:?}", lights.mode());
            let mut ctrl = IndicatorController::with_packet_delay(Duration::ZERO);
            assert!(ctrl.on_battery_check(64, &lights, t0));
            let frame = ctrl.current_frame(&lights);
            assert!(frame.brightness > 0, "{:?}: the charge must show", lights.mode());
            assert_eq!(frame.ring_frames, srgb_frames_to_linear(&[battery_ring_srgb(64)]));
        }
    }
}

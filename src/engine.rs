//! High-level HyperX Cloud Alpha 2 Wireless onboard DSP equalizer controller.
//!
//! Performs read-before-write verification so the headset's onboard flash is only written when
//! gains actually differ, and preserves all other headset settings (volume, mute, sidetone,
//! chat mix) when switching the active onboard EQ slot.

use crate::config::{Config, RingLightMode, StationLightingConfig, StationLightingMode};
use crate::hid::{HidDevice, HidError, HidTransport};
use crate::protocol::{
    BatteryInfo, CHAT_MIX_MAX, CHAT_MIX_MIN, DeviceInfo, EQ_TYPE_PLAYBACK, GenericAudioSettings,
    MAX_MICROPHONE_LEVEL, MIN_HW_EQ_MCU_FW, MicrophoneSettings, ONBOARD_EQ_FREQUENCIES,
    ONBOARD_EQ_SLOT_COUNT, OnboardEqSlot, PromptSoundMode, ProtocolError, RESP_DEVICE_INFO,
    RESP_GENERIC_AUDIO, RESP_LED_BRIGHTNESS, RESP_ONBOARD_EQ, RESP_PROMPT_SOUND, RESP_RF_BATTERY,
    RESP_RF_CONNECTION, STATION_BUTTON_COUNT, STATION_RING_LED_COUNT, SUB_DEVICE_INFO_GET,
    SUB_GENERIC_AUDIO_GET, SUB_LED_BRIGHTNESS_GET, SUB_ONBOARD_EQ_GET, SUB_PROMPT_SOUND_GET,
    SUB_RF_BATTERY_GET, SUB_RF_CONNECTION_GET, WireEqBand, build_button_frame_light_sequence,
    build_get_device_info, build_get_generic_audio_settings, build_get_led_brightness,
    build_get_onboard_eq, build_get_prompt_sound, build_get_rf_battery,
    build_get_rf_connection_status, build_ring_frame_light_sequence,
    build_set_generic_audio_settings, build_set_led_brightness, build_set_onboard_eq,
    build_set_prompt_sound, chat_mix_raw_to_step, gains_to_wire_bands, hsv_to_srgb,
    parse_battery_response, parse_device_info, parse_generic_audio_settings, parse_led_brightness,
    parse_onboard_eq, parse_prompt_sound, parse_rf_connection_status,
    playback_volume_percent_to_raw, srgb_to_linear_led,
};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::thread;
use std::time::Duration;

const HID_TIMEOUT_MS: u32 = 1200;

#[derive(Debug)]
pub enum EngineError {
    Hid(HidError),
    Protocol(ProtocolError),
    UnsupportedFirmware { actual: u16, min_required: u16 },
    UnsupportedSlot { slot: u8, supported: u8 },
    InvalidOnboardCapabilities(String),
    BackupFailed(String),
    BackupNotFound,
    BackupDeviceMismatch,
    InvalidAudioChange(String),
    HeadsetUnavailable,
    VerificationFailed(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hid(e) => write!(f, "{e}"),
            Self::Protocol(e) => write!(f, "{e}"),
            Self::UnsupportedFirmware {
                actual,
                min_required,
            } => write!(
                f,
                "Headset base station MCU firmware {actual} is below minimum {min_required} required for onboard EQ"
            ),
            Self::UnsupportedSlot { slot, supported } => write!(
                f,
                "Onboard EQ slot {slot} is not supported by this headset (supports {supported} slot(s))"
            ),
            Self::InvalidOnboardCapabilities(msg) => {
                write!(f, "Onboard EQ capabilities check failed: {msg}")
            }
            Self::BackupFailed(msg) => write!(f, "Onboard EQ backup failed: {msg}"),
            Self::BackupNotFound => {
                write!(f, "No saved onboard EQ backup exists for this headset yet")
            }
            Self::BackupDeviceMismatch => write!(
                f,
                "Backup belongs to a different headset and cannot be restored to this device"
            ),
            Self::VerificationFailed(msg) => write!(f, "Verification failed: {msg}"),
            Self::InvalidAudioChange(msg) => write!(f, "{msg}"),
            Self::HeadsetUnavailable => write!(f, "The headset is not connected"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<HidError> for EngineError {
    fn from(e: HidError) -> Self {
        Self::Hid(e)
    }
}

impl From<ProtocolError> for EngineError {
    fn from(e: ProtocolError) -> Self {
        Self::Protocol(e)
    }
}

#[derive(Debug, Clone)]
pub struct HeadsetSnapshot {
    pub info: DeviceInfo,
    pub rf_connected: bool,
    pub audio_settings: Option<GenericAudioSettings>,
    pub active_slot: Option<OnboardEqSlot>,
    pub all_slots: [Option<OnboardEqSlot>; ONBOARD_EQ_SLOT_COUNT],
    pub battery: Option<BatteryInfo>,
    pub prompt_mode: Option<PromptSoundMode>,
    pub led_brightness: Option<u8>,
}

#[derive(Debug, Clone)]
pub struct ApplyOutcome {
    pub snapshot: HeadsetSnapshot,
    pub bands_written: bool,
    pub slot_switched: bool,
    pub prompt_updated: bool,
}

pub fn query_device_info<T: HidTransport>(dev: &mut T) -> Result<DeviceInfo, EngineError> {
    let req = build_get_device_info();
    let raw = dev.transact(&req, RESP_DEVICE_INFO, SUB_DEVICE_INFO_GET, HID_TIMEOUT_MS)?;
    Ok(parse_device_info(&raw)?)
}

pub fn query_rf_connected<T: HidTransport>(dev: &mut T) -> Result<bool, EngineError> {
    let req = build_get_rf_connection_status();
    let raw = dev.transact(
        &req,
        RESP_RF_CONNECTION,
        SUB_RF_CONNECTION_GET,
        HID_TIMEOUT_MS,
    )?;
    Ok(parse_rf_connection_status(&raw)?)
}

pub fn query_battery<T: HidTransport>(dev: &mut T) -> Option<BatteryInfo> {
    let req = build_get_rf_battery();
    let mut result = None;
    if let Ok(raw) = dev.transact(&req, RESP_RF_BATTERY, SUB_RF_BATTERY_GET, 400)
        && let Some(b) = parse_battery_response(&raw)
    {
        result = Some(b);
    }
    // The 0x50 0x02 query also emits an unsolicited 0xFB 0x13 battery notification right before
    // 0x51 0x02; drain it so the monitor loop does not treat our own query as a new event.
    result.or(dev.take_battery_notification())
}

pub fn query_generic_audio<T: HidTransport>(
    dev: &mut T,
) -> Result<GenericAudioSettings, EngineError> {
    let audio = read_audio_report(dev)?;
    dev.discard_audio_notifications();
    Ok(audio)
}

fn read_audio_report<T: HidTransport>(dev: &mut T) -> Result<GenericAudioSettings, EngineError> {
    let req = build_get_generic_audio_settings();
    let raw = dev.transact(
        &req,
        RESP_GENERIC_AUDIO,
        SUB_GENERIC_AUDIO_GET,
        HID_TIMEOUT_MS,
    )?;
    Ok(parse_generic_audio_settings(&raw)?)
}

/// One live edit to the generic audio report. The other fields come from the headset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioChange {
    PlaybackVolume { percent: u8 },
    PlaybackMute { muted: bool },
    ChatMix { level: u8 },
    Microphone(MicrophoneChange),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicrophoneChange {
    Gain(u8),
    Mute(bool),
    Monitoring(bool),
    Sidetone(u8),
    Preset(MicrophoneSettings),
}

impl AudioChange {
    pub fn validate(self) -> Result<(), EngineError> {
        match self {
            Self::PlaybackVolume { percent } => {
                if percent > 100 {
                    return Err(EngineError::InvalidAudioChange(
                        "Playback volume must be between 0% and 100%".to_owned(),
                    ));
                }
            }
            Self::PlaybackMute { .. } => {}
            Self::ChatMix { level } => {
                if chat_mix_raw_to_step(level).is_err() {
                    return Err(EngineError::InvalidAudioChange(format!(
                        "Game and chat balance must be between {CHAT_MIX_MIN} and {CHAT_MIX_MAX}"
                    )));
                }
            }
            Self::Microphone(change) => {
                let valid = match change {
                    MicrophoneChange::Gain(level) | MicrophoneChange::Sidetone(level) => {
                        level <= MAX_MICROPHONE_LEVEL
                    }
                    MicrophoneChange::Preset(settings) => settings.levels_valid(),
                    MicrophoneChange::Mute(_) | MicrophoneChange::Monitoring(_) => true,
                };
                if !valid {
                    return Err(EngineError::InvalidAudioChange(format!(
                        "Microphone and sidetone levels must be between 0 and {MAX_MICROPHONE_LEVEL}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn matches(self, audio: &GenericAudioSettings) -> bool {
        match self {
            Self::PlaybackVolume { percent } => {
                percent <= 100 && audio.playback_level == playback_volume_percent_to_raw(percent)
            }
            Self::PlaybackMute { muted } => audio.playback_unmuted != muted,
            Self::ChatMix { level } => {
                (CHAT_MIX_MIN..=CHAT_MIX_MAX).contains(&level) && audio.chat_mix_level == level
            }
            Self::Microphone(change) => match change {
                MicrophoneChange::Gain(level) => audio.microphone_level == level,
                MicrophoneChange::Mute(muted) => audio.microphone_muted == muted,
                MicrophoneChange::Monitoring(enabled) => audio.sidetone_enabled == enabled,
                MicrophoneChange::Sidetone(level) => audio.sidetone_level == level,
                MicrophoneChange::Preset(settings) => MicrophoneSettings::from(audio) == settings,
            },
        }
    }

    fn apply(self, audio: &mut GenericAudioSettings) {
        match self {
            Self::PlaybackVolume { percent } => {
                audio.playback_level = playback_volume_percent_to_raw(percent);
            }
            Self::PlaybackMute { muted } => audio.playback_unmuted = !muted,
            Self::ChatMix { level } => audio.chat_mix_level = level,
            Self::Microphone(change) => match change {
                MicrophoneChange::Gain(level) => audio.microphone_level = level,
                MicrophoneChange::Mute(muted) => audio.microphone_muted = muted,
                MicrophoneChange::Monitoring(enabled) => audio.sidetone_enabled = enabled,
                MicrophoneChange::Sidetone(level) => audio.sidetone_level = level,
                MicrophoneChange::Preset(settings) => {
                    audio.microphone_level = settings.gain;
                    audio.sidetone_enabled = settings.monitoring;
                    audio.sidetone_level = settings.sidetone;
                }
            },
        }
    }
}

pub fn set_audio<T: HidTransport>(
    dev: &mut T,
    change: AudioChange,
) -> Result<GenericAudioSettings, EngineError> {
    set_audio_with_delay(dev, change, Duration::from_millis(30))
}

fn set_audio_with_delay<T: HidTransport>(
    dev: &mut T,
    change: AudioChange,
    poll_delay: Duration,
) -> Result<GenericAudioSettings, EngineError> {
    change.validate()?;
    if dev.take_rf_disconnect() || !query_rf_connected(dev)? {
        return Err(EngineError::HeadsetUnavailable);
    }
    let mut audio = query_live_audio(dev)?;
    if change.matches(&audio) {
        return Ok(audio);
    }
    change.apply(&mut audio);
    let cmd = build_set_generic_audio_settings(&audio);
    dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;
    for _ in 0..8 {
        if !poll_delay.is_zero() {
            thread::sleep(poll_delay);
        }
        let readback = query_live_audio(dev)?;
        if change.matches(&readback) {
            return Ok(readback);
        }
    }
    Err(EngineError::VerificationFailed(format!(
        "The headset did not confirm {change:?}"
    )))
}

pub(crate) fn query_live_audio<T: HidTransport>(
    dev: &mut T,
) -> Result<GenericAudioSettings, EngineError> {
    let audio = read_live_audio(dev)?;
    dev.discard_audio_notifications();
    Ok(audio)
}

/// Read live audio without dropping queued playback events, such as a turn of the station knob.
pub fn read_live_audio<T: HidTransport>(dev: &mut T) -> Result<GenericAudioSettings, EngineError> {
    let audio = read_audio_report(dev)?;
    if dev.take_rf_disconnect() {
        return Err(EngineError::HeadsetUnavailable);
    }
    Ok(audio)
}

pub fn query_onboard_eq<T: HidTransport>(
    dev: &mut T,
    eq_index: u8,
) -> Result<OnboardEqSlot, EngineError> {
    let req = build_get_onboard_eq(EQ_TYPE_PLAYBACK, eq_index);
    let raw = dev.transact(&req, RESP_ONBOARD_EQ, SUB_ONBOARD_EQ_GET, HID_TIMEOUT_MS)?;
    Ok(parse_onboard_eq(&raw)?)
}

/// Read an onboard playback EQ slot and validate its type, index, frequencies, and wire gains.
pub fn query_validated_onboard_eq<T: HidTransport>(
    dev: &mut T,
    eq_index: u8,
) -> Result<OnboardEqSlot, EngineError> {
    let slot = query_onboard_eq(dev, eq_index)?;
    slot.validate_playback(eq_index)?;
    Ok(slot)
}

/// Validate onboard playback EQ capabilities reported in `GenericAudioSettings`.
/// Returns the number of supported playback slots (`1..=ONBOARD_EQ_SLOT_COUNT`).
pub fn validate_onboard_capabilities(audio: &GenericAudioSettings) -> Result<u8, EngineError> {
    if audio.playback_total_bands != ONBOARD_EQ_FREQUENCIES.len() as u8 {
        return Err(EngineError::InvalidOnboardCapabilities(format!(
            "Headset reported {} playback EQ bands (expected {})",
            audio.playback_total_bands,
            ONBOARD_EQ_FREQUENCIES.len()
        )));
    }
    if audio.playback_total_onboard_eq == 0 {
        return Err(EngineError::InvalidOnboardCapabilities(
            "Headset reported 0 onboard playback EQ slots".to_owned(),
        ));
    }
    Ok(audio.playback_total_onboard_eq.min(ONBOARD_EQ_SLOT_COUNT as u8))
}

/// Select active onboard playback EQ slot (`1..=supported_slots`) via `60 01` without writing flash bands.
/// Preserves microphone mute/gain, sidetone, volume, playback mute, and Game/Chat mix.
/// Returns `(confirmed_audio, slot_switched)`.
pub fn select_onboard_slot<T: HidTransport>(
    dev: &mut T,
    target_slot: u8,
) -> Result<(GenericAudioSettings, bool), EngineError> {
    select_onboard_slot_with_delay(dev, target_slot, Duration::from_millis(120))
}

pub(crate) fn select_onboard_slot_with_delay<T: HidTransport>(
    dev: &mut T,
    target_slot: u8,
    poll_delay: Duration,
) -> Result<(GenericAudioSettings, bool), EngineError> {
    if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&target_slot) {
        return Err(EngineError::Protocol(ProtocolError::InvalidSlot(target_slot)));
    }
    if dev.take_rf_disconnect() || !query_rf_connected(dev)? {
        return Err(EngineError::HeadsetUnavailable);
    }
    let mut audio = query_live_audio(dev)?;
    let supported = validate_onboard_capabilities(&audio)?;
    if target_slot > supported {
        return Err(EngineError::UnsupportedSlot {
            slot: target_slot,
            supported,
        });
    }
    if audio.playback_eq_index == target_slot {
        dev.discard_eq_notifications();
        return Ok((audio, false));
    }

    audio.playback_eq_index = target_slot;
    let cmd = build_set_generic_audio_settings(&audio);
    dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;

    for _ in 0..5 {
        if !poll_delay.is_zero() {
            thread::sleep(poll_delay);
        }
        match query_live_audio(dev) {
            Ok(readback) if readback.playback_eq_index == target_slot => {
                dev.discard_eq_notifications();
                return Ok((readback, true));
            }
            Err(EngineError::HeadsetUnavailable) => return Err(EngineError::HeadsetUnavailable),
            Err(EngineError::Hid(HidError::Disconnected)) => {
                return Err(EngineError::Hid(HidError::Disconnected));
            }
            _ => {}
        }
    }
    Err(EngineError::VerificationFailed(format!(
        "Expected active playback_eq_index={target_slot} after switch"
    )))
}

/// Write 10-band gains to a single onboard slot (`66 01`) only if bands differ or `force_write`
/// is true, verifying the readback on that exact slot. Caller must ensure backup & validation first.
pub(crate) fn write_onboard_slot_bands_with_delay<T: HidTransport>(
    dev: &mut T,
    target_slot: u8,
    desired_bands: &[WireEqBand; 10],
    with_depop: bool,
    force_write: bool,
    poll_delay: Duration,
) -> Result<(OnboardEqSlot, bool), EngineError> {
    let current = query_validated_onboard_eq(dev, target_slot)?;
    if !force_write && current.bands == *desired_bands {
        return Ok((current, false));
    }
    let cmd = build_set_onboard_eq(target_slot, desired_bands, with_depop)?;
    dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;

    for _ in 0..6 {
        if !poll_delay.is_zero() {
            thread::sleep(poll_delay);
        }
        match query_validated_onboard_eq(dev, target_slot) {
            Ok(readback) if readback.bands == *desired_bands => {
                return Ok((readback, true));
            }
            Err(EngineError::Hid(HidError::Disconnected)) => {
                return Err(EngineError::Hid(HidError::Disconnected));
            }
            _ => {}
        }
    }
    Err(EngineError::VerificationFailed(format!(
        "Slot {target_slot} readback did not match written EQ bands"
    )))
}

pub fn query_prompt_sound<T: HidTransport>(dev: &mut T) -> Option<PromptSoundMode> {
    let req = build_get_prompt_sound();
    dev.transact(&req, RESP_PROMPT_SOUND, SUB_PROMPT_SOUND_GET, 450)
        .ok()
        .and_then(|raw| parse_prompt_sound(&raw).ok())
}

pub fn set_prompt_sound<T: HidTransport>(
    dev: &mut T,
    mode: PromptSoundMode,
) -> Result<(), EngineError> {
    let cmd = build_set_prompt_sound(mode);
    dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;
    Ok(())
}

pub fn query_led_brightness<T: HidTransport>(dev: &mut T) -> Option<u8> {
    let req = build_get_led_brightness(0);
    dev.transact(&req, RESP_LED_BRIGHTNESS, SUB_LED_BRIGHTNESS_GET, 450)
        .ok()
        .and_then(|raw| parse_led_brightness(&raw).ok())
}

/// Complete rendered hardware lighting state for the base station MCU:
/// global brightness (`0..=100%`), Profile 1 ring frames (linear LED space), and Profile 2
/// button colors (sRGB; `[0, 0, 0]` is encoded as `BUTTON_OFF_RGB` on the wire).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationHardwareFrame {
    pub brightness: u8,
    pub ring_frames: Vec<[[u8; 3]; STATION_RING_LED_COUNT]>,
    pub ring_speed_ms: u16,
    pub button_colors: [[u8; 3]; STATION_BUTTON_COUNT],
}

/// Generate Profile 1 custom lighting frames + speed (ms/frame) for the 21-LED Volume Control Rotary Knob.
pub(crate) fn build_rotary_knob_frames(
    lighting: &StationLightingConfig,
) -> (Vec<[[u8; 3]; STATION_RING_LED_COUNT]>, u16) {
    if lighting.mode() != StationLightingMode::Normal
        || !lighting.ring_enabled
        || lighting.brightness == 0
    {
        return (vec![[[0, 0, 0]; STATION_RING_LED_COUNT]], 0);
    }

    match lighting.ring_mode {
        RingLightMode::Solid => {
            let rgb = srgb_to_linear_led(lighting.ring_color);
            (vec![[rgb; STATION_RING_LED_COUNT]], 0)
        }
        RingLightMode::Breathing => {
            let base = srgb_to_linear_led(lighting.ring_color);
            let steps = 16usize;
            let mut frames = Vec::with_capacity(steps);
            for f in 0..steps {
                let phase = (f as f32 / steps as f32) * std::f32::consts::TAU;
                let intensity = 0.08 + 0.92 * (0.5 - 0.5 * phase.cos());
                let rgb = [
                    (base[0] as f32 * intensity).round() as u8,
                    (base[1] as f32 * intensity).round() as u8,
                    (base[2] as f32 * intensity).round() as u8,
                ];
                frames.push([rgb; STATION_RING_LED_COUNT]);
            }
            (frames, 120)
        }
        RingLightMode::Wave => {
            let mut frames = Vec::with_capacity(STATION_RING_LED_COUNT);
            for f in 0..STATION_RING_LED_COUNT {
                let mut frame = [[0u8; 3]; STATION_RING_LED_COUNT];
                for (led, slot) in frame.iter_mut().enumerate() {
                    let hue = ((led + STATION_RING_LED_COUNT - f) % STATION_RING_LED_COUNT) as f32
                        / STATION_RING_LED_COUNT as f32;
                    *slot = srgb_to_linear_led(hsv_to_srgb(hue, 1.0, 1.0));
                }
                frames.push(frame);
            }
            (frames, 75)
        }
        RingLightMode::ColorCycle => {
            let steps = 18usize;
            let mut frames = Vec::with_capacity(steps);
            for f in 0..steps {
                let hue = f as f32 / steps as f32;
                let rgb = srgb_to_linear_led(hsv_to_srgb(hue, 1.0, 1.0));
                frames.push([rgb; STATION_RING_LED_COUNT]);
            }
            (frames, 160)
        }
    }
}

/// One Profile 1 frame that lights the first `percent` of the 21 ring LEDs in `color` (sRGB),
/// like a level meter, and leaves the rest dark.
pub fn volume_meter_frame(color: [u8; 3], percent: u8) -> [[u8; 3]; STATION_RING_LED_COUNT] {
    let lit = (percent.min(100) as usize * STATION_RING_LED_COUNT + 50) / 100;
    let rgb = srgb_to_linear_led(color);
    let mut frame = [[0u8; 3]; STATION_RING_LED_COUNT];
    for slot in frame.iter_mut().take(lit) {
        *slot = rgb;
    }
    frame
}

/// Apply only the changed parts of `target` compared to `prev` directly to the USB base station MCU.
/// Returns `Ok(true)` if any HID packet was written, or `Ok(false)` when `prev == Some(target)`.
///
/// Orders brightness transitions to avoid flashing stale LEDs when waking from dark/Stealth
/// (writes ring/button frames before raising brightness from 0) and goes dark immediately when
/// returning to 0% brightness.
pub fn apply_station_frame_diff<T: HidTransport>(
    dev: &mut T,
    prev: Option<&StationHardwareFrame>,
    target: &StationHardwareFrame,
    packet_delay: Duration,
) -> Result<bool, EngineError> {
    if prev == Some(target) {
        return Ok(false);
    }
    let br_changed = prev.is_none_or(|p| p.brightness != target.brightness);
    let ring_changed = prev.is_none_or(|p| {
        p.ring_frames != target.ring_frames || p.ring_speed_ms != target.ring_speed_ms
    });
    let btn_changed = prev.is_none_or(|p| p.button_colors != target.button_colors);

    let pause = |mult: u32| {
        if !packet_delay.is_zero() {
            thread::sleep(packet_delay * mult);
        }
    };

    let write_brightness = |dev: &mut T| -> Result<(), EngineError> {
        let br_cmd = build_set_led_brightness(target.brightness.min(100));
        dev.write_and_wait_ack(&br_cmd, HID_TIMEOUT_MS)?;
        pause(3);
        Ok(())
    };
    let write_ring = |dev: &mut T| -> Result<(), EngineError> {
        let ring_seq = build_ring_frame_light_sequence(&target.ring_frames, target.ring_speed_ms);
        for pkt in &ring_seq {
            dev.write_and_wait_ack(pkt, HID_TIMEOUT_MS)?;
            pause(1);
        }
        pause(2);
        Ok(())
    };
    let write_buttons = |dev: &mut T| -> Result<(), EngineError> {
        let btn_seq = build_button_frame_light_sequence(&target.button_colors);
        for pkt in &btn_seq {
            dev.write_and_wait_ack(pkt, HID_TIMEOUT_MS)?;
            pause(2);
        }
        Ok(())
    };

    let waking_from_dark = prev.is_some_and(|p| p.brightness == 0) && target.brightness > 0;
    if waking_from_dark {
        if ring_changed {
            write_ring(dev)?;
        }
        if btn_changed {
            write_buttons(dev)?;
        }
        if br_changed {
            write_brightness(dev)?;
        }
    } else {
        if br_changed {
            write_brightness(dev)?;
        }
        if ring_changed {
            write_ring(dev)?;
        }
        if btn_changed {
            write_buttons(dev)?;
        }
    }

    Ok(br_changed || ring_changed || btn_changed)
}

/// Apply base station lighting settings directly to the USB base station MCU:
/// - Profile 1 (`0x44 0x03` + `0x44 0x04` + `0x42 0x02 mode=6`): 21-LED Volume Control Rotary Knob
///   (Off, Solid, Breathing, Wave, Color Cycle — played natively on the base station MCU).
/// - Profile 2 (`0x44 0x03` + `0x44 0x04` + `0x42 0x02 mode=6`): 6 individual station buttons.
pub fn apply_station_lighting(
    dev: &mut HidDevice,
    lighting: &StationLightingConfig,
) -> Result<(), EngineError> {
    let (ring_frames, ring_speed_ms) = build_rotary_knob_frames(lighting);
    let target = StationHardwareFrame {
        brightness: if lighting.is_fully_off() {
            0
        } else {
            lighting.brightness.min(100)
        },
        ring_frames,
        ring_speed_ms,
        button_colors: lighting.effective_button_colors(),
    };
    let _ = apply_station_frame_diff(dev, None, &target, Duration::from_millis(4))?;
    Ok(())
}

/// Inspect the current headset state without modifying anything.
pub fn inspect_headset<T: HidTransport>(
    dev: &mut T,
    target_slot: u8,
) -> Result<HeadsetSnapshot, EngineError> {
    let info = query_device_info(dev)?;
    let led_brightness = query_led_brightness(dev);
    let rf_connected = query_rf_connected(dev)?;
    if !rf_connected {
        return Ok(HeadsetSnapshot {
            info,
            rf_connected: false,
            audio_settings: None,
            active_slot: None,
            all_slots: [None, None, None],
            battery: None,
            prompt_mode: None,
            led_brightness,
        });
    }

    let audio_settings = query_generic_audio(dev)?;
    let supported = audio_settings
        .playback_total_onboard_eq
        .min(ONBOARD_EQ_SLOT_COUNT as u8);
    let mut all_slots = [None, None, None];
    for idx in 1..=supported {
        if let Ok(slot) = query_validated_onboard_eq(dev, idx) {
            all_slots[idx as usize - 1] = Some(slot);
        }
    }
    let read_slot_idx = if (1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&audio_settings.playback_eq_index) {
        audio_settings.playback_eq_index
    } else {
        target_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8)
    };
    let active_slot = all_slots[read_slot_idx as usize - 1]
        .clone()
        .or_else(|| query_onboard_eq(dev, read_slot_idx).ok());
    let battery = query_battery(dev);
    let prompt_mode = query_prompt_sound(dev);

    Ok(HeadsetSnapshot {
        info,
        rf_connected: true,
        audio_settings: Some(audio_settings),
        active_slot,
        all_slots,
        battery,
        prompt_mode,
        led_brightness,
    })
}

/// Ensure the configured preset is stored in `config.onboard_slot` and selected as the active
/// onboard hardware playback EQ. Validates all supported slots and captures a per-device backup
/// before the first overwrite. Preserves all other headset settings (volume, mute, sidetone, chatmix).
pub fn apply_preset<T: HidTransport>(
    dev: &mut T,
    cfg: &Config,
    force_write: bool,
) -> Result<ApplyOutcome, EngineError> {
    let info = query_device_info(dev)?;
    apply_preset_with_backup_dir(dev, cfg, force_write, info, &Config::backup_dir())
}

pub fn apply_preset_with_backup_dir<T: HidTransport>(
    dev: &mut T,
    cfg: &Config,
    force_write: bool,
    info: DeviceInfo,
    backup_dir: &Path,
) -> Result<ApplyOutcome, EngineError> {
    if info.mcu_fw < MIN_HW_EQ_MCU_FW {
        return Err(EngineError::UnsupportedFirmware {
            actual: info.mcu_fw,
            min_required: MIN_HW_EQ_MCU_FW,
        });
    }

    let led_brightness = query_led_brightness(dev);
    let rf_connected = query_rf_connected(dev)?;
    if !rf_connected {
        return Ok(ApplyOutcome {
            snapshot: HeadsetSnapshot {
                info,
                rf_connected: false,
                audio_settings: None,
                active_slot: None,
                all_slots: [None, None, None],
                battery: None,
                prompt_mode: None,
                led_brightness,
            },
            bands_written: false,
            slot_switched: false,
            prompt_updated: false,
        });
    }

    let mut audio = query_live_audio(dev)?;
    let supported = validate_onboard_capabilities(&audio)?;
    let target_slot = cfg.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
    if target_slot > supported {
        return Err(EngineError::UnsupportedSlot {
            slot: target_slot,
            supported,
        });
    }

    // Read and validate all supported slots before making any write decision.
    let mut validated = Vec::with_capacity(supported as usize);
    let mut all_slots = [None, None, None];
    for idx in 1..=supported {
        let slot = query_validated_onboard_eq(dev, idx)?;
        all_slots[idx as usize - 1] = Some(slot.clone());
        validated.push(slot);
    }

    let desired_bands = gains_to_wire_bands(&cfg.effective_gains());
    let current_target = &validated[target_slot as usize - 1];
    let mut bands_written = false;

    if force_write || current_target.bands != desired_bands {
        // Capture a per-device backup of all original curves before the first overwrite.
        crate::profiles::ensure_backup_before_write(
            backup_dir,
            &info,
            audio.playback_eq_index,
            supported,
            &validated,
        )?;
        let (updated_slot, written) = write_onboard_slot_bands_with_delay(
            dev,
            target_slot,
            &desired_bands,
            cfg.with_depop,
            force_write,
            Duration::from_millis(150),
        )?;
        all_slots[target_slot as usize - 1] = Some(updated_slot);
        bands_written = written;
    }

    let (confirmed_audio, slot_switched) = select_onboard_slot(dev, target_slot)?;
    audio = confirmed_audio;

    // Sync notification prompt sound mode (Tone vs Voice) if it differs from config.
    let mut prompt_updated = false;
    let current_prompt = query_prompt_sound(dev);
    let prompt_mode = if force_write || current_prompt != Some(cfg.prompt_mode) {
        if set_prompt_sound(dev, cfg.prompt_mode).is_ok() {
            prompt_updated = true;
            Some(cfg.prompt_mode)
        } else {
            current_prompt
        }
    } else {
        current_prompt
    };

    let active_slot = all_slots[target_slot as usize - 1].clone();
    let battery = query_battery(dev);

    Ok(ApplyOutcome {
        snapshot: HeadsetSnapshot {
            info,
            rf_connected: true,
            audio_settings: Some(audio),
            active_slot,
            all_slots,
            battery,
            prompt_mode,
            led_brightness,
        },
        bands_written,
        slot_switched,
        prompt_updated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_meter_lights_the_ring_in_proportion_to_the_volume() {
        let lit = |percent| {
            volume_meter_frame([255, 0, 0], percent)
                .iter()
                .filter(|rgb| **rgb != [0, 0, 0])
                .count()
        };
        assert_eq!(lit(0), 0);
        assert_eq!(lit(5), 1);
        assert_eq!(lit(50), 11);
        assert_eq!(lit(95), 20);
        assert_eq!(lit(100), STATION_RING_LED_COUNT);
        assert_eq!(lit(255), STATION_RING_LED_COUNT);

        // Lit LEDs start at index 0 and use the gamma-corrected knob color.
        let frame = volume_meter_frame([239, 35, 60], 50);
        assert_eq!(frame[0], srgb_to_linear_led([239, 35, 60]));
        assert_eq!(frame[10], frame[0]);
        assert_eq!(frame[11], [0, 0, 0]);
    }

    struct FakeAudioTransport {
        rf_connected: bool,
        audio: GenericAudioSettings,
        apply_writes: bool,
        disconnect_on_write: bool,
        disconnect_on_readback: bool,
        rf_loss_during_audio_read: bool,
        rf_disconnect_pending: bool,
        writes: Vec<[u8; crate::protocol::REPORT_LEN]>,
        queries: usize,
        audio_notifications_discarded: usize,
    }

    impl FakeAudioTransport {
        fn new(audio: GenericAudioSettings) -> Self {
            Self {
                rf_connected: true,
                audio,
                apply_writes: true,
                disconnect_on_write: false,
                disconnect_on_readback: false,
                rf_loss_during_audio_read: false,
                rf_disconnect_pending: false,
                writes: Vec::new(),
                queries: 0,
                audio_notifications_discarded: 0,
            }
        }

        fn encode_audio_reply(&self) -> [u8; crate::protocol::REPORT_LEN] {
            let s = &self.audio;
            let mut raw = [0u8; crate::protocol::REPORT_LEN];
            raw[0] = RESP_GENERIC_AUDIO;
            raw[1] = SUB_GENERIC_AUDIO_GET;
            raw[2] = s.features_l;
            raw[3] = s.features_h;
            raw[4] = u8::from(s.microphone_muted);
            raw[5] = s.microphone_level;
            raw[6] = s.microphone_polar_pattern;
            raw[7] = u8::from(s.global_filter_high_pass) | (u8::from(s.global_filter_low_pass) << 1);
            raw[8] = u8::from(s.sidetone_enabled);
            raw[9] = s.sidetone_level;
            raw[10] = u8::from(s.balance_enabled);
            raw[11] = s.balance_level;
            raw[12] = s.chat_mix_level;
            raw[13] = u8::from(s.playback_unmuted);
            raw[14] = s.playback_level;
            raw[15] = s.playback_eq_index;
            raw[16] = s.microphone_eq_index;
            raw[17] = s.playback_eq_step;
            raw[18] = s.microphone_eq_step;
            raw[23] = s.playback_total_onboard_eq;
            raw[24] = s.microphone_total_onboard_eq;
            raw[25] = s.playback_total_bands;
            raw[26] = s.microphone_total_bands;
            raw[27] = u8::from(s.reverse_mute_lighting);
            raw
        }
    }

    impl HidTransport for FakeAudioTransport {
        fn transact(
            &mut self,
            _request: &[u8; crate::protocol::REPORT_LEN],
            expected_report: u8,
            expected_sub: u8,
            _timeout_ms: u32,
        ) -> Result<[u8; crate::protocol::REPORT_LEN], HidError> {
            self.queries += 1;
            if self.disconnect_on_readback && !self.writes.is_empty() {
                return Err(HidError::Disconnected);
            }
            match (expected_report, expected_sub) {
                (RESP_RF_CONNECTION, SUB_RF_CONNECTION_GET) => {
                    let mut raw = [0u8; crate::protocol::REPORT_LEN];
                    raw[0] = RESP_RF_CONNECTION;
                    raw[1] = SUB_RF_CONNECTION_GET;
                    raw[2] = u8::from(self.rf_connected);
                    Ok(raw)
                }
                (RESP_GENERIC_AUDIO, SUB_GENERIC_AUDIO_GET) => {
                    if self.rf_loss_during_audio_read {
                        self.rf_disconnect_pending = true;
                    }
                    Ok(self.encode_audio_reply())
                }
                _ => Err(HidError::Timeout { op: "unexpected" }),
            }
        }

        fn write_and_wait_ack(
            &mut self,
            request: &[u8; crate::protocol::REPORT_LEN],
            _timeout_ms: u32,
        ) -> Result<(), HidError> {
            self.writes.push(*request);
            if self.disconnect_on_write {
                return Err(HidError::Disconnected);
            }
            if self.apply_writes
                && request[0] == crate::protocol::CMD_GENERIC_AUDIO
                && request[1] == crate::protocol::SUB_GENERIC_AUDIO_SET
            {
                self.audio.microphone_muted = request[2] != 0;
                self.audio.microphone_level = request[3];
                self.audio.microphone_polar_pattern = request[4];
                self.audio.global_filter_high_pass = (request[5] & 0x01) != 0;
                self.audio.global_filter_low_pass = (request[5] & 0x02) != 0;
                self.audio.sidetone_enabled = request[6] != 0;
                self.audio.sidetone_level = request[7];
                self.audio.balance_enabled = request[8] != 0;
                self.audio.balance_level = request[9];
                self.audio.chat_mix_level = request[10];
                self.audio.playback_unmuted = request[11] != 0;
                self.audio.playback_level = request[12];
                self.audio.playback_eq_index = request[13];
                self.audio.microphone_eq_index = request[14];
                self.audio.reverse_mute_lighting = request[15] != 0;
            }
            Ok(())
        }

        fn take_battery_notification(&mut self) -> Option<BatteryInfo> {
            None
        }

        fn discard_audio_notifications(&mut self) {
            self.audio_notifications_discarded += 1;
        }

        fn discard_eq_notifications(&mut self) {}

        fn take_rf_disconnect(&mut self) -> bool {
            std::mem::take(&mut self.rf_disconnect_pending)
        }
    }

    fn non_default_audio_with_muted_mic() -> GenericAudioSettings {
        GenericAudioSettings {
            features_l: 0x5A,
            features_h: 0x01,
            microphone_muted: true,
            microphone_level: 14,
            microphone_polar_pattern: 2,
            global_filter_high_pass: true,
            global_filter_low_pass: true,
            sidetone_enabled: true,
            sidetone_level: 11,
            balance_enabled: true,
            balance_level: 55,
            chat_mix_level: 128,
            playback_unmuted: true,
            playback_level: 16,
            playback_eq_index: 2,
            microphone_eq_index: 1,
            playback_eq_step: 1,
            microphone_eq_step: 1,
            playback_total_onboard_eq: 3,
            microphone_total_onboard_eq: 0,
            playback_total_bands: 10,
            microphone_total_bands: 0,
            reverse_mute_lighting: true,
        }
    }

    #[test]
    fn set_audio_changes_only_target_field_and_preserves_non_default_fixture() {
        let initial = non_default_audio_with_muted_mic();
        let baseline_set = build_set_generic_audio_settings(&initial);
        let mut dev = FakeAudioTransport::new(initial.clone());

        // 1. Change Game/Chat mix independently: ONLY byte 10 changes.
        let after_mix =
            set_audio_with_delay(&mut dev, AudioChange::ChatMix { level: 125 }, Duration::ZERO)
                .unwrap();
        assert_eq!(dev.writes.len(), 1);
        let mix_cmd = dev.writes[0];
        for i in 0..crate::protocol::REPORT_LEN {
            if i == 10 {
                assert_eq!(mix_cmd[i], 125);
            } else {
                assert_eq!(mix_cmd[i], baseline_set[i], "unexpected byte change at offset {i}");
            }
        }
        assert!(after_mix.microphone_muted);
        assert_eq!(after_mix.chat_mix_level, 125);
        assert!(after_mix.playback_unmuted);
        assert_eq!(after_mix.playback_eq_index, 2);

        // 2. Redundant identical write is skipped completely.
        let same =
            set_audio_with_delay(&mut dev, AudioChange::ChatMix { level: 125 }, Duration::ZERO)
                .unwrap();
        assert_eq!(dev.writes.len(), 1);
        assert_eq!(same.chat_mix_level, 125);

        // 3. Mute playback independently: ONLY byte 11 flips 1 -> 0 (opposite polarity).
        let after_mute =
            set_audio_with_delay(&mut dev, AudioChange::PlaybackMute { muted: true }, Duration::ZERO)
                .unwrap();
        assert_eq!(dev.writes.len(), 2);
        let mute_cmd = dev.writes[1];
        for i in 0..crate::protocol::REPORT_LEN {
            if i == 11 {
                assert_eq!(mute_cmd[i], 0);
            } else {
                assert_eq!(mute_cmd[i], mix_cmd[i], "unexpected byte change at offset {i}");
            }
        }
        assert!(!after_mute.playback_unmuted);
        assert!(after_mute.microphone_muted);
        assert_eq!(after_mute.chat_mix_level, 125);
        assert_eq!(after_mute.sidetone_level, 11);
        assert_eq!(after_mute.playback_level, 16);

        // 4. Unmute playback: ONLY byte 11 flips 0 -> 1.
        let after_unmute = set_audio_with_delay(
            &mut dev,
            AudioChange::PlaybackMute { muted: false },
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(dev.writes.len(), 3);
        assert_eq!(dev.writes[2][11], 1);
        assert!(after_unmute.playback_unmuted);
        assert!(after_unmute.microphone_muted);
    }

    #[test]
    fn set_audio_rejects_invalid_bounds_before_touching_transport() {
        let mut dev = FakeAudioTransport::new(non_default_audio_with_muted_mic());
        for bad in [
            AudioChange::ChatMix { level: 122 },
            AudioChange::ChatMix { level: 134 },
            AudioChange::PlaybackVolume { percent: 101 },
            AudioChange::Microphone(MicrophoneChange::Gain(21)),
            AudioChange::Microphone(MicrophoneChange::Sidetone(21)),
            AudioChange::Microphone(MicrophoneChange::Preset(MicrophoneSettings {
                gain: 21,
                monitoring: true,
                sidetone: 3,
            })),
            AudioChange::Microphone(MicrophoneChange::Preset(MicrophoneSettings {
                gain: 3,
                monitoring: false,
                sidetone: 255,
            })),
        ] {
            let err = set_audio_with_delay(&mut dev, bad, Duration::ZERO).unwrap_err();
            assert!(matches!(err, EngineError::InvalidAudioChange(_)));
        }
        assert_eq!(dev.queries, 0);
        assert!(dev.writes.is_empty());
    }

    #[test]
    fn microphone_edits_round_trip_and_change_only_the_documented_bytes() {
        let initial = non_default_audio_with_muted_mic();
        let baseline = build_set_generic_audio_settings(&initial);
        for level in [0, 1, 10, 19, 20] {
            for (change, offset) in [
                (MicrophoneChange::Gain(level), 3),
                (MicrophoneChange::Sidetone(level), 7),
            ] {
                let mut dev = FakeAudioTransport::new(initial.clone());
                let change = AudioChange::Microphone(change);
                let confirmed = set_audio_with_delay(&mut dev, change, Duration::ZERO).unwrap();
                let mut expected = baseline;
                expected[offset] = level;
                assert_eq!(dev.writes, [expected]);
                assert_eq!(build_set_generic_audio_settings(&confirmed), expected);
                set_audio_with_delay(&mut dev, change, Duration::ZERO).unwrap();
                assert_eq!(dev.writes.len(), 1, "identical edits must not write again");
            }
        }

        let mut dev = FakeAudioTransport::new(initial);
        let mut expected = baseline;
        for (change, offset, byte) in [
            (MicrophoneChange::Monitoring(false), 6, 0),
            (MicrophoneChange::Monitoring(true), 6, 1),
            (MicrophoneChange::Mute(false), 2, 0),
            (MicrophoneChange::Mute(true), 2, 1),
        ] {
            let confirmed =
                set_audio_with_delay(&mut dev, AudioChange::Microphone(change), Duration::ZERO)
                    .unwrap();
            expected[offset] = byte;
            assert_eq!(dev.writes.last(), Some(&expected));
            assert_eq!(build_set_generic_audio_settings(&confirmed), expected);
        }
        assert_eq!(dev.writes.len(), 4);
    }

    #[test]
    fn every_saved_microphone_preset_preserves_mute_and_playback() {
        for settings in [
            MicrophoneSettings {
                gain: 11,
                monitoring: true,
                sidetone: 6,
            },
            MicrophoneSettings {
                gain: 7,
                monitoring: false,
                sidetone: 9,
            },
            MicrophoneSettings {
                gain: 4,
                monitoring: true,
                sidetone: 1,
            },
        ] {
            let mut audio = non_default_audio_with_muted_mic();
            audio.playback_unmuted = false;
            let mut expected = build_set_generic_audio_settings(&audio);
            expected[3] = settings.gain;
            expected[6] = u8::from(settings.monitoring);
            expected[7] = settings.sidetone;
            let mut dev = FakeAudioTransport::new(audio);
            let confirmed = set_audio_with_delay(
                &mut dev,
                AudioChange::Microphone(MicrophoneChange::Preset(settings)),
                Duration::ZERO,
            )
            .unwrap();
            assert_eq!(dev.writes, [expected]);
            assert_eq!(
                dev.writes[0][2], 1,
                "the set report must keep the microphone muted"
            );
            assert!(confirmed.microphone_muted);
            assert!(!confirmed.playback_unmuted);
        }
    }

    #[test]
    fn microphone_requires_a_fresh_link_and_matching_readback() {
        let unmute = AudioChange::Microphone(MicrophoneChange::Mute(false));
        let mut dev = FakeAudioTransport::new(non_default_audio_with_muted_mic());

        dev.rf_connected = false;
        assert!(matches!(
            set_audio_with_delay(&mut dev, unmute, Duration::ZERO),
            Err(EngineError::HeadsetUnavailable)
        ));
        dev.rf_connected = true;
        dev.rf_loss_during_audio_read = true;
        assert!(matches!(
            set_audio_with_delay(&mut dev, unmute, Duration::ZERO),
            Err(EngineError::HeadsetUnavailable)
        ));
        assert!(dev.writes.is_empty());

        dev.rf_loss_during_audio_read = false;
        dev.apply_writes = false;
        assert!(matches!(
            set_audio_with_delay(&mut dev, unmute, Duration::ZERO),
            Err(EngineError::VerificationFailed(_))
        ));
        assert_eq!(
            dev.writes.len(),
            1,
            "failed confirmation must not repeat the write"
        );
        assert!(dev.audio.microphone_muted);
    }

    #[test]
    fn microphone_refresh_reads_physical_settings_without_writing_or_draining_playback_events() {
        let mut dev = FakeAudioTransport::new(non_default_audio_with_muted_mic());
        dev.audio.microphone_muted = false;
        dev.audio.microphone_level = 6;
        dev.audio.sidetone_enabled = false;
        dev.audio.sidetone_level = 4;
        let actual = read_live_audio(&mut dev).unwrap();
        assert_eq!(actual, dev.audio);
        assert_eq!(dev.queries, 1);
        assert_eq!(dev.audio_notifications_discarded, 0);
        assert!(dev.writes.is_empty());
    }

    #[test]
    fn set_audio_reports_readback_mismatch_headset_unavailable_and_disconnect() {
        // Readback mismatch: device ignores write and keeps old value.
        let mut stuck = FakeAudioTransport::new(non_default_audio_with_muted_mic());
        stuck.apply_writes = false;
        let err = set_audio_with_delay(
            &mut stuck,
            AudioChange::ChatMix { level: 131 },
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::VerificationFailed(_)));
        assert_eq!(stuck.writes.len(), 1);

        // Headset sleeping / RF disconnected: never writes.
        let mut sleeping = FakeAudioTransport::new(non_default_audio_with_muted_mic());
        sleeping.rf_connected = false;
        let err = set_audio_with_delay(
            &mut sleeping,
            AudioChange::PlaybackMute { muted: true },
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::HeadsetUnavailable));
        assert!(sleeping.writes.is_empty());

        // Disconnect during pending write.
        let mut drop_write = FakeAudioTransport::new(non_default_audio_with_muted_mic());
        drop_write.disconnect_on_write = true;
        let err = set_audio_with_delay(
            &mut drop_write,
            AudioChange::ChatMix { level: 124 },
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::Hid(HidError::Disconnected)));

        // Disconnect during readback confirmation.
        let mut drop_read = FakeAudioTransport::new(non_default_audio_with_muted_mic());
        drop_read.disconnect_on_readback = true;
        let err = set_audio_with_delay(
            &mut drop_read,
            AudioChange::PlaybackMute { muted: true },
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::Hid(HidError::Disconnected)));
    }
}

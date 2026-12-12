//! High-level HyperX Cloud Alpha 2 Wireless onboard DSP equalizer controller.
//!
//! Performs read-before-write verification so the headset's onboard flash is only written when
//! gains actually differ, and preserves all other headset settings (volume, mute, sidetone,
//! chat mix) when switching the active onboard EQ slot.

use crate::config::{Config, RingLightMode, StationLightingConfig};
use crate::hid::{HidDevice, HidError};
use crate::protocol::{
    BatteryInfo, DeviceInfo, EQ_TYPE_PLAYBACK, GenericAudioSettings, MAX_PLAYBACK_VOLUME_RAW,
    MIN_HW_EQ_MCU_FW,
    OnboardEqSlot, PromptSoundMode, ProtocolError, RESP_DEVICE_INFO, RESP_GENERIC_AUDIO,
    RESP_LED_BRIGHTNESS, RESP_ONBOARD_EQ, RESP_PROMPT_SOUND, RESP_RF_BATTERY, RESP_RF_CONNECTION,
    STATION_RING_LED_COUNT, SUB_DEVICE_INFO_GET, SUB_GENERIC_AUDIO_GET, SUB_LED_BRIGHTNESS_GET,
    SUB_ONBOARD_EQ_GET, SUB_PROMPT_SOUND_GET, SUB_RF_BATTERY_GET, SUB_RF_CONNECTION_GET,
    build_button_frame_light_sequence, build_get_device_info, build_get_generic_audio_settings,
    build_get_led_brightness, build_get_onboard_eq, build_get_prompt_sound, build_get_rf_battery,
    build_get_rf_connection_status, build_ring_frame_light_sequence,
    build_set_generic_audio_settings, build_set_led_brightness, build_set_onboard_eq,
    build_set_prompt_sound, gains_to_wire_bands, hsv_to_srgb, parse_battery_response,
    parse_device_info, parse_generic_audio_settings, parse_led_brightness, parse_onboard_eq,
    parse_prompt_sound, parse_rf_connection_status, srgb_to_linear_led,
};
use std::fmt;
use std::thread;
use std::time::Duration;

const HID_TIMEOUT_MS: u32 = 1200;

#[derive(Debug)]
pub enum EngineError {
    Hid(HidError),
    Protocol(ProtocolError),
    UnsupportedFirmware { actual: u16, min_required: u16 },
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
            Self::VerificationFailed(msg) => write!(f, "Verification failed: {msg}"),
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

pub fn query_device_info(dev: &mut HidDevice) -> Result<DeviceInfo, EngineError> {
    let req = build_get_device_info();
    let raw = dev.transact(&req, RESP_DEVICE_INFO, SUB_DEVICE_INFO_GET, HID_TIMEOUT_MS)?;
    Ok(parse_device_info(&raw)?)
}

pub fn query_rf_connected(dev: &mut HidDevice) -> Result<bool, EngineError> {
    let req = build_get_rf_connection_status();
    let raw = dev.transact(
        &req,
        RESP_RF_CONNECTION,
        SUB_RF_CONNECTION_GET,
        HID_TIMEOUT_MS,
    )?;
    Ok(parse_rf_connection_status(&raw)?)
}

pub fn query_battery(dev: &mut HidDevice) -> Option<BatteryInfo> {
    let req = build_get_rf_battery();
    let mut result = None;
    if let Ok(raw) = dev.transact(&req, RESP_RF_BATTERY, SUB_RF_BATTERY_GET, 400)
        && let Some(b) = parse_battery_response(&raw)
    {
        result = Some(b);
    }
    // The 0x50 0x02 query also emits an unsolicited 0xFB 0x13 battery notification right before
    // 0x51 0x02; drain it so the monitor loop does not treat our own query as a new event.
    while let Some(notif) = dev.pop_notification() {
        if let crate::protocol::Notification::BatteryChanged(b) = notif
            && result.is_none()
        {
            result = Some(b);
        }
    }
    result
}

pub fn query_generic_audio(dev: &mut HidDevice) -> Result<GenericAudioSettings, EngineError> {
    let req = build_get_generic_audio_settings();
    let raw = dev.transact(
        &req,
        RESP_GENERIC_AUDIO,
        SUB_GENERIC_AUDIO_GET,
        HID_TIMEOUT_MS,
    )?;
    Ok(parse_generic_audio_settings(&raw)?)
}

/// Set the headset's hardware playback level (raw `0..=20`), the only gain stage besides the EQ
/// bands that the HID protocol exposes. It is the same level the station knob controls.
///
/// The set report also carries mic mute, sidetone and chat mix, so it starts from a fresh read.
pub fn set_playback_level(dev: &mut HidDevice, level: u8) -> Result<(), EngineError> {
    let level = level.min(MAX_PLAYBACK_VOLUME_RAW);
    let mut audio = query_generic_audio(dev)?;
    if audio.playback_level == level {
        return Ok(());
    }
    audio.playback_level = level;
    let cmd = build_set_generic_audio_settings(&audio);
    dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(30));
        if query_generic_audio(dev)?.playback_level == level {
            return Ok(());
        }
    }
    Err(EngineError::VerificationFailed(format!(
        "Expected playback level {level} after the change"
    )))
}

pub fn query_onboard_eq(dev: &mut HidDevice, eq_index: u8) -> Result<OnboardEqSlot, EngineError> {
    let req = build_get_onboard_eq(EQ_TYPE_PLAYBACK, eq_index);
    let raw = dev.transact(&req, RESP_ONBOARD_EQ, SUB_ONBOARD_EQ_GET, HID_TIMEOUT_MS)?;
    Ok(parse_onboard_eq(&raw)?)
}

pub fn query_prompt_sound(dev: &mut HidDevice) -> Option<PromptSoundMode> {
    let req = build_get_prompt_sound();
    dev.transact(&req, RESP_PROMPT_SOUND, SUB_PROMPT_SOUND_GET, 450)
        .ok()
        .and_then(|raw| parse_prompt_sound(&raw).ok())
}

pub fn set_prompt_sound(dev: &mut HidDevice, mode: PromptSoundMode) -> Result<(), EngineError> {
    let cmd = build_set_prompt_sound(mode);
    dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;
    Ok(())
}

pub fn query_led_brightness(dev: &mut HidDevice) -> Option<u8> {
    let req = build_get_led_brightness(0);
    dev.transact(&req, RESP_LED_BRIGHTNESS, SUB_LED_BRIGHTNESS_GET, 450)
        .ok()
        .and_then(|raw| parse_led_brightness(&raw).ok())
}

/// Generate Profile 1 custom lighting frames + speed (ms/frame) for the 21-LED Volume Control Rotary Knob.
fn build_rotary_knob_frames(
    lighting: &StationLightingConfig,
) -> (Vec<[[u8; 3]; STATION_RING_LED_COUNT]>, u16) {
    if !lighting.all_lights_enabled || !lighting.ring_enabled || lighting.brightness == 0 {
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

/// Show `percent` volume on the volume control circle in the knob color. Leaves the buttons as
/// they are; `apply_station_lighting` puts the configured circle effect back afterwards.
pub fn show_volume_on_ring(
    dev: &mut HidDevice,
    lighting: &StationLightingConfig,
    percent: u8,
) -> Result<(), EngineError> {
    // A station with every light off runs at 0% brightness, which would hide the meter.
    if lighting.is_fully_off() {
        let br_cmd = build_set_led_brightness(lighting.brightness.min(100));
        dev.write_and_wait_ack(&br_cmd, HID_TIMEOUT_MS)?;
    }
    let frame = volume_meter_frame(lighting.ring_color, percent);
    for pkt in &build_ring_frame_light_sequence(&[frame], 0) {
        dev.write_and_wait_ack(pkt, HID_TIMEOUT_MS)?;
        thread::sleep(Duration::from_millis(4));
    }
    Ok(())
}

/// Apply base station lighting settings directly to the USB base station MCU:
/// - Profile 1 (`0x44 0x03` + `0x44 0x04` + `0x42 0x02 mode=6`): 21-LED Volume Control Rotary Knob
///   (Off, Solid, Breathing, Wave, Color Cycle — played natively on the base station MCU).
/// - Profile 2 (`0x44 0x03` + `0x44 0x04` + `0x42 0x02 mode=6`): 6 individual station buttons.
pub fn apply_station_lighting(
    dev: &mut HidDevice,
    lighting: &StationLightingConfig,
) -> Result<(), EngineError> {
    // 1. Set global LED brightness (0 when fully off, else 0..100%)
    let target_br = if lighting.is_fully_off() {
        0
    } else {
        lighting.brightness.min(100)
    };
    let br_cmd = build_set_led_brightness(target_br);
    dev.write_and_wait_ack(&br_cmd, HID_TIMEOUT_MS)?;
    thread::sleep(Duration::from_millis(12));

    // 2. Program Profile 1 (21-LED Volume Control Rotary Knob) custom lighting frames
    let (ring_frames, ring_speed_ms) = build_rotary_knob_frames(lighting);
    let ring_seq = build_ring_frame_light_sequence(&ring_frames, ring_speed_ms);
    for pkt in &ring_seq {
        dev.write_and_wait_ack(pkt, HID_TIMEOUT_MS)?;
        thread::sleep(Duration::from_millis(4));
    }
    thread::sleep(Duration::from_millis(10));

    // 3. Program Profile 2 (6 Individual Station Buttons) custom lighting frames
    let btn_colors = lighting.effective_button_colors();
    let btn_seq = build_button_frame_light_sequence(&btn_colors);
    for pkt in &btn_seq {
        dev.write_and_wait_ack(pkt, HID_TIMEOUT_MS)?;
        thread::sleep(Duration::from_millis(8));
    }

    Ok(())
}

/// Inspect the current headset state without modifying anything.
pub fn inspect_headset(dev: &mut HidDevice, target_slot: u8) -> Result<HeadsetSnapshot, EngineError> {
    let info = query_device_info(dev)?;
    let led_brightness = query_led_brightness(dev);
    let rf_connected = query_rf_connected(dev)?;
    if !rf_connected {
        return Ok(HeadsetSnapshot {
            info,
            rf_connected: false,
            audio_settings: None,
            active_slot: None,
            battery: None,
            prompt_mode: None,
            led_brightness,
        });
    }

    let audio_settings = query_generic_audio(dev)?;
    let read_slot_idx = if audio_settings.playback_eq_index >= 1 {
        audio_settings.playback_eq_index
    } else {
        target_slot
    };
    let active_slot = query_onboard_eq(dev, read_slot_idx).ok();
    let battery = query_battery(dev);
    let prompt_mode = query_prompt_sound(dev);

    Ok(HeadsetSnapshot {
        info,
        rf_connected: true,
        audio_settings: Some(audio_settings),
        active_slot,
        battery,
        prompt_mode,
        led_brightness,
    })
}

/// Ensure the configured preset is stored in `config.onboard_slot` and selected as the active
/// onboard hardware playback EQ. Preserves all other headset settings (volume, mute, sidetone, chatmix).
pub fn apply_preset(
    dev: &mut HidDevice,
    cfg: &Config,
    force_write: bool,
) -> Result<ApplyOutcome, EngineError> {
    let info = query_device_info(dev)?;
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
                battery: None,
                prompt_mode: None,
                led_brightness,
            },
            bands_written: false,
            slot_switched: false,
            prompt_updated: false,
        });
    }

    let target_slot = cfg.onboard_slot.clamp(1, 3);
    let desired_bands = gains_to_wire_bands(&cfg.effective_gains());

    // 1. Check current bands stored in target onboard slot; only write if different or forced.
    let current_slot = query_onboard_eq(dev, target_slot)?;
    let mut bands_written = false;

    if force_write || current_slot.bands != desired_bands {
        let cmd = build_set_onboard_eq(target_slot, &desired_bands, cfg.with_depop)?;
        dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;

        // Wait for the headset's Airoha MCU/flash to commit the updated EQ slot.
        let mut verified = false;
        for _ in 0..6 {
            thread::sleep(Duration::from_millis(150));
            if let Ok(readback) = query_onboard_eq(dev, target_slot)
                && readback.bands == desired_bands
            {
                verified = true;
                break;
            }
        }
        if !verified {
            return Err(EngineError::VerificationFailed(format!(
                "Slot {target_slot} readback did not match written EQ bands"
            )));
        }
        bands_written = true;
    }

    // 2. Ensure target onboard EQ slot is active while preserving all other headset settings.
    let mut audio = query_generic_audio(dev)?;
    let mut slot_switched = false;

    if audio.playback_eq_index != target_slot {
        audio.playback_eq_index = target_slot;
        let cmd = build_set_generic_audio_settings(&audio);
        dev.write_and_wait_ack(&cmd, HID_TIMEOUT_MS)?;

        let mut verified_audio = None;
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(120));
            if let Ok(a) = query_generic_audio(dev)
                && a.playback_eq_index == target_slot
            {
                verified_audio = Some(a);
                break;
            }
        }
        audio = verified_audio.ok_or_else(|| {
            EngineError::VerificationFailed(format!(
                "Expected active playback_eq_index={target_slot} after switch"
            ))
        })?;
        slot_switched = true;
    }

    // 3. Sync notification prompt sound mode (Tone vs Voice) if it differs from config.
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

    let active_slot = query_onboard_eq(dev, target_slot).ok();
    let battery = query_battery(dev);

    Ok(ApplyOutcome {
        snapshot: HeadsetSnapshot {
            info,
            rf_connected: true,
            audio_settings: Some(audio),
            active_slot,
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
}

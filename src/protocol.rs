//! Pure HyperX Universal HID protocol encoder/decoder for Cloud Alpha 2 Wireless.
//!
//! All HID reports on `VID_03F0&PID_08BE&MI_02` (UsagePage 0xFF13, Usage 0xFF00) are 64 bytes.

use serde::{Deserialize, Serialize};
use std::fmt;

pub const HYPERX_VID: u16 = 0x03F0;
pub const ALPHA2_BASE_PID: u16 = 0x08BE;
pub const UNIVERSAL_USAGE_PAGE: u16 = 0xFF13;
pub const UNIVERSAL_USAGE: u16 = 0xFF00;
pub const REPORT_LEN: usize = 64;

/// Minimum MCU firmware version required by NGENUITY for Cloud Alpha 2 Wireless onboard HW EQ.
pub const MIN_HW_EQ_MCU_FW: u16 = 24870; // 0x6126

/// Standard 10-band onboard EQ center frequencies (Hz) for HyperX Cloud Alpha 2 Wireless.
pub const ONBOARD_EQ_FREQUENCIES: [u16; 10] = [
    32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000,
];

/// Onboard EQ band filter type (biquad peaking filter = 0x04).
pub const FILTER_TYPE_BIQUAD: u8 = 0x04;

/// Playback EQ target type (`0x01`).
pub const EQ_TYPE_PLAYBACK: u8 = 0x01;

/// Number of onboard playback EQ slots supported by Cloud Alpha 2 Wireless.
pub const ONBOARD_EQ_SLOT_COUNT: usize = 3;

/// Gain range supported by Cloud Alpha 2 Wireless onboard EQ (±8.0 dB).
pub const MIN_GAIN_DB: f32 = -8.0;
pub const MAX_GAIN_DB: f32 = 8.0;

// Report IDs (Out -> In)
pub const CMD_DEVICE_INFO: u8 = 0x10;
pub const RESP_DEVICE_INFO: u8 = 0x11;
pub const SUB_DEVICE_INFO_GET: u8 = 0x01;

pub const CMD_GENERAL_KEY: u8 = 0x20;
pub const RESP_GENERAL_KEY: u8 = 0x21;
pub const SUB_GENERAL_KEY_SETUP: u8 = 0x01;
pub const SUB_GENERAL_KEY_DATA: u8 = 0x02;
pub const SUB_GENERAL_KEY_GET_PAGES: u8 = 0x03;
pub const SUB_GENERAL_KEY_GET_DATA: u8 = 0x04;

/// General-key table parameters verified on Cloud Alpha 2 Wireless (`03F0:08BE`, `FF13:FF00`).
pub const GENERAL_KEY_DEFS_PER_PAGE: usize = 15;
pub const GENERAL_KEY_PROFILE_DEFAULT: u8 = 0;
pub const GENERAL_KEY_LAYER_BASE: u8 = 1;
pub const GENERAL_KEY_RECORD_LEN: usize = 4;

pub const CMD_LED_BRIGHTNESS: u8 = 0x40;
pub const RESP_LED_BRIGHTNESS: u8 = 0x41;
pub const SUB_LED_BRIGHTNESS_SET: u8 = 0x01;
pub const SUB_LED_BRIGHTNESS_GET: u8 = 0x02;

pub const CMD_LIGHTING_PRESET: u8 = 0x42;
pub const SUB_LIGHTING_PRESET_SET: u8 = 0x02;

pub const CMD_FRAME_LIGHT: u8 = 0x44;
pub const SUB_FRAME_LIGHT_CONFIG: u8 = 0x03;
pub const SUB_FRAME_LIGHT_DATA: u8 = 0x04;

pub const CMD_RF_BATTERY: u8 = 0x50;
pub const RESP_RF_BATTERY: u8 = 0x51;
pub const SUB_RF_BATTERY_GET: u8 = 0x02;

pub const CMD_RF_CONNECTION: u8 = 0x52;
pub const RESP_RF_CONNECTION: u8 = 0x53;
pub const SUB_RF_CONNECTION_GET: u8 = 0x01;

pub const CMD_GENERIC_AUDIO: u8 = 0x60;
pub const RESP_GENERIC_AUDIO: u8 = 0x61;
pub const SUB_GENERIC_AUDIO_SET: u8 = 0x01;
pub const SUB_GENERIC_AUDIO_GET: u8 = 0x02;

pub const CMD_PROMPT_SOUND: u8 = 0x62;
pub const RESP_PROMPT_SOUND: u8 = 0x63;
pub const SUB_PROMPT_SOUND_SET: u8 = 0x01;
pub const SUB_PROMPT_SOUND_GET: u8 = 0x02;

pub const CMD_ONBOARD_EQ: u8 = 0x66;
pub const RESP_ONBOARD_EQ: u8 = 0x67;
pub const SUB_ONBOARD_EQ_SET: u8 = 0x01;
pub const SUB_ONBOARD_EQ_GET: u8 = 0x02;

pub const REPORT_NOTIFICATION: u8 = 0xFB;
pub const REPORT_ACK: u8 = 0xFF;

/// HyperX Cloud Alpha 2 Wireless base station LED layout:
/// - Profile 1: 21 volume control rotary knob LEDs (indices `0..21`).
/// - Profile 2: 6 individual station buttons (indices `0..6`).
pub const STATION_PROFILE_RING: u16 = 1;
pub const STATION_PROFILE_BUTTONS: u16 = 2;
pub const STATION_BUTTON_COUNT: usize = 6;
pub const STATION_RING_LED_COUNT: usize = 21;

/// Maximum raw playback volume step reported by Cloud Alpha 2 Wireless (`0..=20` -> `0..=100%`).
pub const MAX_PLAYBACK_VOLUME_RAW: u8 = 20;
pub const MAX_MICROPHONE_LEVEL: u8 = 20;
pub const CHAT_MIX_MIN: u8 = 123;
pub const CHAT_MIX_CENTER: u8 = 128;
pub const CHAT_MIX_MAX: u8 = 133;
pub const CHAT_MIX_STEP_MIN: i8 = -5;
pub const CHAT_MIX_STEP_MAX: i8 = 5;

/// Direction field value for static/custom lighting modes.
pub const DIRECTION_NONE: u8 = 0;

/// Cloud Alpha 2 Wireless button-off sentinel RGB.
/// The base station MCU treats `(0, 0, 0)` on Profile 2 buttons as "unassigned/default",
/// whereas `(0, 0, 1)` turns that individual button LED off.
pub const BUTTON_OFF_RGB: [u8; 3] = [0, 0, 1];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    ShortReport { expected: usize, actual: usize },
    UnexpectedHeader { expected: (u8, u8), actual: (u8, u8) },
    InvalidSlot(u8),
    InvalidEqType { expected: u8, actual: u8 },
    SlotIndexMismatch { expected: u8, actual: u8 },
    InvalidBandFrequency { band: usize, expected: u16, actual: u16 },
    InvalidBandGain { band: usize, byte0: u8, byte1: u8 },
    InvalidChatMixRaw(u8),
    InvalidChatMixStep(i8),
    InvalidGeneralKeyCount(usize),
    GeneralKeyPageMismatch { expected: u8, actual: u8 },
    GeneralKeyStatusError { sub_id: u8, status: u8 },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShortReport { expected, actual } => {
                write!(f, "HID report too short: expected >= {expected} bytes, got {actual}")
            }
            Self::UnexpectedHeader { expected, actual } => write!(
                f,
                "Unexpected HID header: expected 0x{:02X}/0x{:02X}, got 0x{:02X}/0x{:02X}",
                expected.0, expected.1, actual.0, actual.1
            ),
            Self::InvalidSlot(s) => write!(f, "Invalid onboard EQ slot index: {s} (expected 1..=3)"),
            Self::InvalidEqType { expected, actual } => write!(
                f,
                "Unexpected onboard EQ type: expected 0x{expected:02X}, got 0x{actual:02X}"
            ),
            Self::SlotIndexMismatch { expected, actual } => write!(
                f,
                "Onboard EQ slot mismatch: requested slot {expected}, got slot {actual}"
            ),
            Self::InvalidBandFrequency {
                band,
                expected,
                actual,
            } => write!(
                f,
                "Unexpected frequency on band {}: expected {expected} Hz, got {actual} Hz",
                band + 1
            ),
            Self::InvalidBandGain { band, byte0, byte1 } => write!(
                f,
                "Invalid gain bytes on band {}: 0x{byte0:02X} 0x{byte1:02X}",
                band + 1
            ),
            Self::InvalidChatMixRaw(v) => write!(
                f,
                "Invalid game/chat balance value: {v} (expected {CHAT_MIX_MIN}..={CHAT_MIX_MAX})"
            ),
            Self::InvalidChatMixStep(s) => write!(
                f,
                "Invalid game/chat balance step: {s} (expected {CHAT_MIX_STEP_MIN}..={CHAT_MIX_STEP_MAX})"
            ),
            Self::InvalidGeneralKeyCount(n) => write!(
                f,
                "Invalid general-key definition count: {n} (expected 1..=255)"
            ),
            Self::GeneralKeyPageMismatch { expected, actual } => write!(
                f,
                "General-key page mismatch: requested page {expected}, got page {actual}"
            ),
            Self::GeneralKeyStatusError { sub_id, status } => write!(
                f,
                "General-key command 0x20/0x{sub_id:02X} returned non-zero status 0x{status:02X}"
            ),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Single onboard EQ band in wire representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireEqBand {
    pub gain_byte0: u8, // bit 7 = sign (1 if negative), bits 0..6 = integer dB
    pub gain_byte1: u8, // tenths of a dB (0..=9)
    pub frequency_hz: u16,
    pub filter_type: u8,
}

impl WireEqBand {
    pub fn from_db(frequency_hz: u16, gain_db: f32) -> Self {
        let (b0, b1) = encode_gain(gain_db);
        Self {
            gain_byte0: b0,
            gain_byte1: b1,
            frequency_hz,
            filter_type: FILTER_TYPE_BIQUAD,
        }
    }

    pub fn gain_db(&self) -> f32 {
        decode_gain(self.gain_byte0, self.gain_byte1)
    }
}

/// Encode floating-point dB gain into HyperX Universal sign-magnitude 0.1 dB wire format.
///
/// Values are clamped to `[-8.0, +8.0]` dB and rounded to the nearest 0.1 dB before splitting
/// into integer and tenths digits (avoiding the floor/round carry edge case near `.95`).
pub fn encode_gain(gain_db: f32) -> (u8, u8) {
    let clamped = if gain_db.is_nan() {
        0.0
    } else {
        gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB)
    };
    let tenths_total = (clamped.abs() * 10.0).round() as u32;
    if tenths_total == 0 {
        return (0, 0);
    }
    let sign = if clamped < 0.0 { 0x80u8 } else { 0x00u8 };
    let int_part = (tenths_total / 10).min(0x7F) as u8;
    let frac_part = (tenths_total % 10) as u8;
    (sign | int_part, frac_part)
}

/// Decode HyperX Universal sign-magnitude 0.1 dB wire bytes back into dB.
pub fn decode_gain(b0: u8, b1: u8) -> f32 {
    let negative = (b0 & 0x80) != 0;
    let int_part = (b0 & 0x7F) as f32;
    let frac_part = (b1.min(9)) as f32 * 0.1;
    let mag = int_part + frac_part;
    if negative && mag > 0.0 {
        -mag
    } else {
        mag
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub serial: String,
    pub mcu_fw: u16,
    pub headset_fw: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericAudioSettings {
    pub features_l: u8,
    pub features_h: u8,
    pub microphone_muted: bool,
    pub microphone_level: u8,
    pub microphone_polar_pattern: u8,
    pub global_filter_high_pass: bool,
    pub global_filter_low_pass: bool,
    pub sidetone_enabled: bool,
    pub sidetone_level: u8,
    pub balance_enabled: bool,
    pub balance_level: u8,
    pub chat_mix_level: u8,
    pub playback_unmuted: bool,
    pub playback_level: u8,
    pub playback_eq_index: u8,
    pub microphone_eq_index: u8,
    pub playback_eq_step: u8,
    pub microphone_eq_step: u8,
    pub playback_total_onboard_eq: u8,
    pub microphone_total_onboard_eq: u8,
    pub playback_total_bands: u8,
    pub microphone_total_bands: u8,
    pub reverse_mute_lighting: bool,
}

/// Presettable microphone settings in raw headset steps. Mute is a separate live control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrophoneSettings {
    pub gain: u8,
    pub monitoring: bool,
    pub sidetone: u8,
}

impl MicrophoneSettings {
    pub fn levels_valid(self) -> bool {
        self.gain <= MAX_MICROPHONE_LEVEL && self.sidetone <= MAX_MICROPHONE_LEVEL
    }
}

impl From<&GenericAudioSettings> for MicrophoneSettings {
    fn from(audio: &GenericAudioSettings) -> Self {
        Self {
            gain: audio.microphone_level,
            monitoring: audio.sidetone_enabled,
            sidetone: audio.sidetone_level,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardEqSlot {
    pub profile_mask: u16,
    pub eq_type: u8,
    pub eq_index: u8,
    pub bands: [WireEqBand; 10],
}

impl OnboardEqSlot {
    /// Validate that a read playback EQ slot matches the requested slot index, playback type,
    /// standard 10-band frequencies, and in-range wire gains.
    pub fn validate_playback(&self, expected_index: u8) -> Result<(), ProtocolError> {
        if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&expected_index) {
            return Err(ProtocolError::InvalidSlot(expected_index));
        }
        if self.eq_type != EQ_TYPE_PLAYBACK {
            return Err(ProtocolError::InvalidEqType {
                expected: EQ_TYPE_PLAYBACK,
                actual: self.eq_type,
            });
        }
        if self.eq_index != expected_index {
            return Err(ProtocolError::SlotIndexMismatch {
                expected: expected_index,
                actual: self.eq_index,
            });
        }
        for (i, band) in self.bands.iter().enumerate() {
            if band.frequency_hz != ONBOARD_EQ_FREQUENCIES[i] {
                return Err(ProtocolError::InvalidBandFrequency {
                    band: i,
                    expected: ONBOARD_EQ_FREQUENCIES[i],
                    actual: band.frequency_hz,
                });
            }
            let int_part = band.gain_byte0 & 0x7F;
            if band.gain_byte1 > 9 || int_part > 8 || (int_part == 8 && band.gain_byte1 > 0) {
                return Err(ProtocolError::InvalidBandGain {
                    band: i,
                    byte0: band.gain_byte0,
                    byte1: band.gain_byte1,
                });
            }
        }
        Ok(())
    }

    pub fn gains_db(&self) -> [f32; 10] {
        std::array::from_fn(|i| self.bands[i].gain_db())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryInfo {
    pub charging: bool,
    pub percent: u8,
}

/// Headset notification prompt sound mode (`0x62` / `0x63`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PromptSoundMode {
    /// Beep / tone notifications (`0`).
    #[default]
    Tone,
    /// Spoken voice prompts (`1`).
    Voice,
}

impl PromptSoundMode {
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Tone => 0,
            Self::Voice => 1,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        if v == 1 { Self::Voice } else { Self::Tone }
    }
}

/// Base station hardware lighting mode selector (`0x42 0x02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LightingPresetMode {
    TurnOff,
    #[default]
    Solid,
    Breathing,
    Wave,
    ColorCycle,
    CustomFrame,
}

impl LightingPresetMode {
    pub fn as_u8(self) -> u8 {
        match self {
            Self::TurnOff => 0,
            Self::Solid => 1,
            Self::Breathing => 2,
            Self::Wave => 3,
            Self::ColorCycle => 4,
            Self::CustomFrame => 6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notification {
    BrightnessChanged { percent: u8 },
    RfConnectionChanged { connected: bool },
    BatteryChanged(BatteryInfo),
    ChatMixChanged { level: u8 },
    PlaybackMuteChanged { unmuted: bool },
    PlaybackLevelChanged { level: u8 },
    PlaybackEqChanged { eq_index: u8 },
    MicrophoneChanged,
    Other { sub_id: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneralKeyPagesInfo {
    pub reported_pages: u8,
    pub total_assignments: u8,
}

impl GeneralKeyPagesInfo {
    /// Cloud Alpha 2 Wireless MCU can report `reported_pages = 0` alongside
    /// `total_assignments = 18 (0x12)` for its 2-page 6-key × 3-gesture table.
    pub fn effective_pages(self) -> u8 {
        let from_count = self
            .total_assignments
            .div_ceil(GENERAL_KEY_DEFS_PER_PAGE as u8);
        self.reported_pages.max(from_count)
    }
}

pub fn build_get_general_key_pages(profile: u8, layer: u8) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_GENERAL_KEY;
    buf[1] = SUB_GENERAL_KEY_GET_PAGES;
    buf[2] = profile;
    buf[3] = layer;
    buf
}

pub fn parse_general_key_pages(raw: &[u8]) -> Result<GeneralKeyPagesInfo, ProtocolError> {
    if raw.len() < 4 {
        return Err(ProtocolError::ShortReport {
            expected: 4,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_GENERAL_KEY || raw[1] != SUB_GENERAL_KEY_GET_PAGES {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_GENERAL_KEY, SUB_GENERAL_KEY_GET_PAGES),
            actual: (raw[0], raw[1]),
        });
    }
    Ok(GeneralKeyPagesInfo {
        reported_pages: raw[2],
        total_assignments: raw[3],
    })
}

pub fn build_get_general_key_page(profile: u8, page: u8) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_GENERAL_KEY;
    buf[1] = SUB_GENERAL_KEY_GET_DATA;
    buf[2] = profile;
    buf[3] = page;
    buf
}

pub fn parse_general_key_page(
    raw: &[u8],
    expected_page: u8,
    record_count: usize,
) -> Result<Vec<[u8; GENERAL_KEY_RECORD_LEN]>, ProtocolError> {
    let count = record_count.min(GENERAL_KEY_DEFS_PER_PAGE);
    let needed = 4 + count * GENERAL_KEY_RECORD_LEN;
    if raw.len() < needed {
        return Err(ProtocolError::ShortReport {
            expected: needed,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_GENERAL_KEY || raw[1] != SUB_GENERAL_KEY_GET_DATA {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_GENERAL_KEY, SUB_GENERAL_KEY_GET_DATA),
            actual: (raw[0], raw[1]),
        });
    }
    if raw[2] != expected_page {
        return Err(ProtocolError::GeneralKeyPageMismatch {
            expected: expected_page,
            actual: raw[2],
        });
    }
    if raw[3] != 0 {
        return Err(ProtocolError::GeneralKeyStatusError {
            sub_id: SUB_GENERAL_KEY_GET_DATA,
            status: raw[3],
        });
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 4 + i * GENERAL_KEY_RECORD_LEN;
        out.push([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
    }
    Ok(out)
}

pub fn build_set_general_key_setup(
    profile: u16,
    layer: u8,
    total_records: usize,
) -> Result<[u8; REPORT_LEN], ProtocolError> {
    if total_records == 0 || total_records > u8::MAX as usize {
        return Err(ProtocolError::InvalidGeneralKeyCount(total_records));
    }
    let total_pages = total_records.div_ceil(GENERAL_KEY_DEFS_PER_PAGE) as u8;
    let [prof_lo, prof_hi] = profile.to_le_bytes();
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_GENERAL_KEY;
    buf[1] = SUB_GENERAL_KEY_SETUP;
    buf[2] = prof_lo;
    buf[3] = prof_hi;
    buf[4] = total_pages;
    buf[5] = layer;
    buf[6] = total_records as u8;
    Ok(buf)
}

pub fn build_set_general_key_page(
    page: u8,
    records: &[[u8; GENERAL_KEY_RECORD_LEN]],
) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_GENERAL_KEY;
    buf[1] = SUB_GENERAL_KEY_DATA;
    buf[2] = page;
    buf[3] = 0x00;
    for (i, rec) in records.iter().take(GENERAL_KEY_DEFS_PER_PAGE).enumerate() {
        let off = 4 + i * GENERAL_KEY_RECORD_LEN;
        buf[off..off + GENERAL_KEY_RECORD_LEN].copy_from_slice(rec);
    }
    buf
}

pub fn parse_set_general_key_page_ack(
    raw: &[u8],
    expected_page: u8,
) -> Result<(), ProtocolError> {
    if raw.len() < 4 {
        return Err(ProtocolError::ShortReport {
            expected: 4,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_GENERAL_KEY || raw[1] != SUB_GENERAL_KEY_DATA {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_GENERAL_KEY, SUB_GENERAL_KEY_DATA),
            actual: (raw[0], raw[1]),
        });
    }
    if raw[2] != expected_page {
        return Err(ProtocolError::GeneralKeyPageMismatch {
            expected: expected_page,
            actual: raw[2],
        });
    }
    if raw[3] != 0 {
        return Err(ProtocolError::GeneralKeyStatusError {
            sub_id: SUB_GENERAL_KEY_DATA,
            status: raw[3],
        });
    }
    Ok(())
}

pub fn build_get_device_info() -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_DEVICE_INFO;
    buf[1] = SUB_DEVICE_INFO_GET;
    buf
}

pub fn build_get_rf_connection_status() -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_RF_CONNECTION;
    buf[1] = SUB_RF_CONNECTION_GET;
    buf
}

pub fn build_get_rf_battery() -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_RF_BATTERY;
    buf[1] = SUB_RF_BATTERY_GET;
    buf
}

pub fn build_get_generic_audio_settings() -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_GENERIC_AUDIO;
    buf[1] = SUB_GENERIC_AUDIO_GET;
    buf
}

pub fn build_set_generic_audio_settings(s: &GenericAudioSettings) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_GENERIC_AUDIO;
    buf[1] = SUB_GENERIC_AUDIO_SET;
    buf[2] = u8::from(s.microphone_muted);
    buf[3] = s.microphone_level;
    buf[4] = s.microphone_polar_pattern;
    buf[5] = u8::from(s.global_filter_high_pass) | (u8::from(s.global_filter_low_pass) << 1);
    buf[6] = u8::from(s.sidetone_enabled);
    buf[7] = s.sidetone_level;
    buf[8] = u8::from(s.balance_enabled);
    buf[9] = s.balance_level;
    buf[10] = s.chat_mix_level;
    buf[11] = u8::from(s.playback_unmuted);
    buf[12] = s.playback_level;
    buf[13] = s.playback_eq_index;
    buf[14] = s.microphone_eq_index;
    buf[15] = u8::from(s.reverse_mute_lighting);
    buf
}

pub fn build_get_prompt_sound() -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_PROMPT_SOUND;
    buf[1] = SUB_PROMPT_SOUND_GET;
    buf
}

pub fn build_set_prompt_sound(mode: PromptSoundMode) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_PROMPT_SOUND;
    buf[1] = SUB_PROMPT_SOUND_SET;
    buf[2] = mode.as_u8();
    buf
}

pub fn parse_prompt_sound(raw: &[u8]) -> Result<PromptSoundMode, ProtocolError> {
    if raw.len() < 3 {
        return Err(ProtocolError::ShortReport {
            expected: 3,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_PROMPT_SOUND || raw[1] != SUB_PROMPT_SOUND_GET {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_PROMPT_SOUND, SUB_PROMPT_SOUND_GET),
            actual: (raw[0], raw[1]),
        });
    }
    Ok(PromptSoundMode::from_u8(raw[2]))
}

/// Convert percentage `0..=100` to HyperX LED brightness raw byte `0..=255`.
pub fn brightness_percent_to_raw(percent: u8) -> u8 {
    if percent >= 100 {
        255
    } else {
        ((percent as u16 * 255) / 100) as u8
    }
}

/// Convert HyperX LED brightness raw byte `0..=255` back to percentage `0..=100`.
pub fn brightness_raw_to_percent(raw: u8) -> u8 {
    (((raw as u16) * 100 + 127) / 255).min(100) as u8
}

pub fn build_get_led_brightness(profile: u8) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_LED_BRIGHTNESS;
    buf[1] = SUB_LED_BRIGHTNESS_GET;
    buf[2] = profile;
    buf
}

pub fn build_set_led_brightness(percent: u8) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_LED_BRIGHTNESS;
    buf[1] = SUB_LED_BRIGHTNESS_SET;
    buf[2] = 0x00;
    buf[3] = 0x00;
    buf[4] = brightness_percent_to_raw(percent);
    buf
}

pub fn parse_led_brightness(raw: &[u8]) -> Result<u8, ProtocolError> {
    if raw.len() < 3 {
        return Err(ProtocolError::ShortReport {
            expected: 3,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_LED_BRIGHTNESS || raw[1] != SUB_LED_BRIGHTNESS_GET {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_LED_BRIGHTNESS, SUB_LED_BRIGHTNESS_GET),
            actual: (raw[0], raw[1]),
        });
    }
    Ok(brightness_raw_to_percent(raw[2]))
}

/// Build the lighting mode commit report (`0x42 0x02`) for base station lighting profiles.
pub fn build_set_lighting_preset_mode(
    profile: u16,
    mode: LightingPresetMode,
    duration_ms: u16,
    direction: u8,
    color_type: u8,
    color: [u8; 3],
) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    let [prof_lo, prof_hi] = profile.to_le_bytes();
    let [dur_lo, dur_hi] = duration_ms.to_le_bytes();
    buf[0] = CMD_LIGHTING_PRESET;
    buf[1] = SUB_LIGHTING_PRESET_SET;
    buf[2] = prof_lo;
    buf[3] = prof_hi;
    buf[4] = mode.as_u8();
    buf[5] = dur_lo;
    buf[6] = dur_hi;
    buf[7] = direction;
    buf[8] = color_type;
    buf[9] = color[0];
    buf[10] = color[1];
    buf[11] = color[2];
    buf
}

/// Convert Cloud Alpha 2 Wireless raw playback volume (`0..=20`) into `0..=100%`.
pub fn playback_volume_raw_to_percent(raw: u8) -> u8 {
    raw.min(MAX_PLAYBACK_VOLUME_RAW) * 5
}

/// Convert `0..=100%` into the nearest Cloud Alpha 2 Wireless raw playback level (`0..=20`).
pub fn playback_volume_percent_to_raw(percent: u8) -> u8 {
    (percent.min(100) + 2) / 5
}

/// Convert raw hardware Game/Chat mix (`123..=133`) into a signed balance step (`-5..=+5`, `0` centered).
pub fn chat_mix_raw_to_step(raw: u8) -> Result<i8, ProtocolError> {
    if !(CHAT_MIX_MIN..=CHAT_MIX_MAX).contains(&raw) {
        return Err(ProtocolError::InvalidChatMixRaw(raw));
    }
    Ok((raw as i16 - CHAT_MIX_CENTER as i16) as i8)
}

/// Convert a signed balance step (`-5..=+5`, `0` centered) into raw hardware Game/Chat mix (`123..=133`).
pub fn chat_mix_step_to_raw(step: i8) -> Result<u8, ProtocolError> {
    if !(CHAT_MIX_STEP_MIN..=CHAT_MIX_STEP_MAX).contains(&step) {
        return Err(ProtocolError::InvalidChatMixStep(step));
    }
    Ok((CHAT_MIX_CENTER as i16 + step as i16) as u8)
}

/// Human-readable direction and step label for a Game/Chat balance step (`-5..=+5`).
pub fn format_chat_mix_step(step: i8) -> String {
    if step < 0 {
        format!("Game {step}")
    } else if step > 0 {
        format!("Chat +{step}")
    } else {
        "Centered (0)".to_owned()
    }
}

/// Human-readable direction and step label for a raw Game/Chat mix byte (`123..=133`).
pub fn format_chat_mix_raw(raw: u8) -> Option<String> {
    chat_mix_raw_to_step(raw).ok().map(format_chat_mix_step)
}

/// Convert an sRGB UI color into linear PWM RGB for physical RGB LEDs so reds, oranges,
/// and mid-tones do not wash out into pink/pastel on hardware LEDs.
pub fn srgb_to_linear_led(rgb: [u8; 3]) -> [u8; 3] {
    rgb.map(|c| {
        if c == 0 {
            0
        } else if c == 255 {
            255
        } else {
            let lin = (c as f32 / 255.0).powf(2.2) * 255.0;
            (lin.round() as u8).max(1)
        }
    })
}

/// Convert HSV (`h` in `0.0..1.0`, `s` in `0.0..1.0`, `v` in `0.0..1.0`) into sRGB `[r, g, b]`.
pub fn hsv_to_srgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h6 = h.rem_euclid(1.0) * 6.0;
    let c = v * s;
    let x = c * (1.0 - ((h6 % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h6 as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    ]
}

/// Build the Profile 1 custom frame-lighting packet sequence (`0x44 0x03`, `2 * frames.len()` × `0x44 0x04`,
/// and `0x42 0x02` `mode = 6` commit) for the 21-LED Volume Control Rotary Knob.
///
/// Cloud Alpha 2 Wireless does not implement hardware preset modes (`0..4`) on Profile 1;
/// all rotary knob lighting (Off, Solid, Breathing, Wave, Color Cycle) is played from onboard
/// Profile 1 custom frames (`2` packets per frame: packet `2*f` = LEDs 0..19, packet `2*f+1` = LED 20).
/// Colors in `frames` are expected in linear hardware LED space (already gamma-corrected).
pub fn build_ring_frame_light_sequence(
    frames: &[[[u8; 3]; STATION_RING_LED_COUNT]],
    speed_ms: u16,
) -> Vec<[u8; REPORT_LEN]> {
    let frame_count = frames.len().clamp(1, 255);
    let total_packets = (frame_count * 2) as u16;
    let [pkts_lo, pkts_hi] = total_packets.to_le_bytes();
    let [prof_lo, prof_hi] = STATION_PROFILE_RING.to_le_bytes();

    let mut out = Vec::with_capacity(2 + frame_count * 2);

    // Packet 0: Frame lighting header (profile=1, scenario=0)
    let mut cfg = [0u8; REPORT_LEN];
    cfg[0] = CMD_FRAME_LIGHT;
    cfg[1] = SUB_FRAME_LIGHT_CONFIG;
    cfg[2] = frame_count as u8;
    cfg[3] = pkts_lo;
    cfg[4] = pkts_hi;
    cfg[5] = prof_lo;
    cfg[6] = prof_hi;
    cfg[7] = 0x00; // scenario = standard lighting
    out.push(cfg);

    // Data packets: global_packet_index (u16 LE) in buf[2..4]
    for (f_idx, frame) in frames.iter().take(frame_count).enumerate() {
        // Page 0: LEDs 0..=19
        let p0_idx = (f_idx * 2) as u16;
        let [p0_lo, p0_hi] = p0_idx.to_le_bytes();
        let mut pkt0 = [0u8; REPORT_LEN];
        pkt0[0] = CMD_FRAME_LIGHT;
        pkt0[1] = SUB_FRAME_LIGHT_DATA;
        pkt0[2] = p0_lo;
        pkt0[3] = p0_hi;
        for (i, rgb) in frame.iter().take(20).enumerate() {
            let off = 4 + i * 3;
            pkt0[off] = rgb[0];
            pkt0[off + 1] = rgb[1];
            pkt0[off + 2] = rgb[2];
        }
        out.push(pkt0);

        // Page 1: LED 20
        let p1_idx = (f_idx * 2 + 1) as u16;
        let [p1_lo, p1_hi] = p1_idx.to_le_bytes();
        let mut pkt1 = [0u8; REPORT_LEN];
        pkt1[0] = CMD_FRAME_LIGHT;
        pkt1[1] = SUB_FRAME_LIGHT_DATA;
        pkt1[2] = p1_lo;
        pkt1[3] = p1_hi;
        pkt1[4] = frame[20][0];
        pkt1[5] = frame[20][1];
        pkt1[6] = frame[20][2];
        out.push(pkt1);
    }

    // Final commit: mode=6 (CustomFrame), profile=1, duration=speed_ms
    let commit = build_set_lighting_preset_mode(
        STATION_PROFILE_RING,
        LightingPresetMode::CustomFrame,
        speed_ms,
        DIRECTION_NONE,
        0,
        [0, 0, 0],
    );
    out.push(commit);

    out
}

/// Build the 3-packet Profile 2 custom frame-lighting sequence (`0x44 0x03`, `0x44 0x04`, `0x42 0x02`)
/// for the 6 individual base station buttons (`profile = 2`, `1` packet per frame, `scenario = 0`).
///
/// Any button with `[0, 0, 0]` is encoded as `BUTTON_OFF_RGB` (`[0, 0, 1]`) due to a base station
/// firmware quirk where all-zero RGB leaves the button at its factory default color.
pub fn build_button_frame_light_sequence(
    button_colors: &[[u8; 3]; STATION_BUTTON_COUNT],
) -> [[u8; REPORT_LEN]; 3] {
    // Packet 0: Frame lighting header
    //   buf[2]    = frames_count (1)
    //   buf[3..5] = total_packets = per_frame_pages * frames_count (1, u16 LE)
    //   buf[5..7] = profile (2 = station buttons, u16 LE)
    //   buf[7]    = scenario (0 = standard lighting)
    let mut cfg = [0u8; REPORT_LEN];
    let [prof_lo, prof_hi] = STATION_PROFILE_BUTTONS.to_le_bytes();
    cfg[0] = CMD_FRAME_LIGHT;
    cfg[1] = SUB_FRAME_LIGHT_CONFIG;
    cfg[2] = 0x01; // frames_count = 1
    cfg[3] = 0x01; // total_packets_lo = 1
    cfg[4] = 0x00; // total_packets_hi = 0
    cfg[5] = prof_lo;
    cfg[6] = prof_hi;
    cfg[7] = 0x00; // scenario = standard lighting

    // Packet 1: Frame lighting RGB data (frame=0, packet=0 -> 6 station buttons at bytes 4..22)
    let mut pkt0 = [0u8; REPORT_LEN];
    pkt0[0] = CMD_FRAME_LIGHT;
    pkt0[1] = SUB_FRAME_LIGHT_DATA;
    pkt0[2] = 0x00; // frame_index = 0
    pkt0[3] = 0x00; // packet_index = 0
    for (i, &rgb) in button_colors.iter().enumerate() {
        let hw = if rgb == [0, 0, 0] {
            BUTTON_OFF_RGB
        } else {
            srgb_to_linear_led(rgb)
        };
        let off = 4 + i * 3;
        pkt0[off] = hw[0];
        pkt0[off + 1] = hw[1];
        pkt0[off + 2] = hw[2];
    }

    // Packet 2: Commit Profile 2 custom frame via mode=6
    let commit = build_set_lighting_preset_mode(
        STATION_PROFILE_BUTTONS,
        LightingPresetMode::CustomFrame,
        0,
        DIRECTION_NONE,
        0,
        [0, 0, 0],
    );

    [cfg, pkt0, commit]
}

pub fn build_get_onboard_eq(eq_type: u8, eq_index: u8) -> [u8; REPORT_LEN] {
    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_ONBOARD_EQ;
    buf[1] = SUB_ONBOARD_EQ_GET;
    buf[2] = 0x00; // desired_profile
    buf[3] = eq_type;
    buf[4] = eq_index;
    buf
}

pub fn profile_mask_for_slot(eq_index: u8) -> Result<u16, ProtocolError> {
    if !(1..=16).contains(&eq_index) {
        return Err(ProtocolError::InvalidSlot(eq_index));
    }
    Ok(1u16 << (eq_index - 1))
}

pub fn build_set_onboard_eq(
    eq_index: u8,
    bands: &[WireEqBand; 10],
    with_depop: bool,
) -> Result<[u8; REPORT_LEN], ProtocolError> {
    let mask = profile_mask_for_slot(eq_index)?;
    let [mask_lo, mask_hi] = mask.to_le_bytes();

    let mut buf = [0u8; REPORT_LEN];
    buf[0] = CMD_ONBOARD_EQ;
    buf[1] = SUB_ONBOARD_EQ_SET;
    buf[2] = mask_lo;
    buf[3] = mask_hi;
    buf[4] = EQ_TYPE_PLAYBACK;
    buf[5] = eq_index;

    for (i, band) in bands.iter().enumerate() {
        let base = 6 + i * 5;
        let [freq_lo, freq_hi] = band.frequency_hz.to_le_bytes();
        buf[base] = band.gain_byte0;
        buf[base + 1] = band.gain_byte1;
        buf[base + 2] = freq_lo;
        buf[base + 3] = freq_hi;
        buf[base + 4] = band.filter_type;
    }

    buf[63] = u8::from(with_depop);
    Ok(buf)
}

pub fn parse_device_info(raw: &[u8]) -> Result<DeviceInfo, ProtocolError> {
    if raw.len() < 48 {
        return Err(ProtocolError::ShortReport {
            expected: 48,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_DEVICE_INFO || raw[1] != SUB_DEVICE_INFO_GET {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_DEVICE_INFO, SUB_DEVICE_INFO_GET),
            actual: (raw[0], raw[1]),
        });
    }
    let serial_bytes = &raw[2..18];
    let end = serial_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(serial_bytes.len());
    let serial = String::from_utf8_lossy(&serial_bytes[..end]).into_owned();

    // Base station MCU FW follows PID 0x08BE (bytes 41..45: be 08 <fw_lo> <fw_hi>)
    // Headset FW follows PID 0x0BBE (bytes 45..49: be 0b <fw_lo> <fw_hi>)
    let mcu_fw = u16::from_le_bytes([raw[43], raw[44]]);
    let headset_fw = u16::from_le_bytes([raw[47], raw[48]]);

    Ok(DeviceInfo {
        serial,
        mcu_fw,
        headset_fw,
    })
}

pub fn parse_rf_connection_status(raw: &[u8]) -> Result<bool, ProtocolError> {
    if raw.len() < 3 {
        return Err(ProtocolError::ShortReport {
            expected: 3,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_RF_CONNECTION || raw[1] != SUB_RF_CONNECTION_GET {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_RF_CONNECTION, SUB_RF_CONNECTION_GET),
            actual: (raw[0], raw[1]),
        });
    }
    Ok(raw[2] != 0)
}

pub fn parse_generic_audio_settings(raw: &[u8]) -> Result<GenericAudioSettings, ProtocolError> {
    if raw.len() < 28 {
        return Err(ProtocolError::ShortReport {
            expected: 28,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_GENERIC_AUDIO || raw[1] != SUB_GENERIC_AUDIO_GET {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_GENERIC_AUDIO, SUB_GENERIC_AUDIO_GET),
            actual: (raw[0], raw[1]),
        });
    }
    Ok(GenericAudioSettings {
        features_l: raw[2],
        features_h: raw[3],
        microphone_muted: raw[4] != 0,
        microphone_level: raw[5],
        microphone_polar_pattern: raw[6],
        global_filter_high_pass: (raw[7] & 0x01) != 0,
        global_filter_low_pass: (raw[7] & 0x02) != 0,
        sidetone_enabled: raw[8] != 0,
        sidetone_level: raw[9],
        balance_enabled: raw[10] != 0,
        balance_level: raw[11],
        chat_mix_level: raw[12],
        playback_unmuted: raw[13] != 0,
        playback_level: raw[14],
        playback_eq_index: raw[15],
        microphone_eq_index: raw[16],
        playback_eq_step: raw[17],
        microphone_eq_step: raw[18],
        playback_total_onboard_eq: raw[23],
        microphone_total_onboard_eq: raw[24],
        playback_total_bands: raw[25],
        microphone_total_bands: raw[26],
        reverse_mute_lighting: raw[27] != 0,
    })
}

pub fn parse_onboard_eq(raw: &[u8]) -> Result<OnboardEqSlot, ProtocolError> {
    if raw.len() < 56 {
        return Err(ProtocolError::ShortReport {
            expected: 56,
            actual: raw.len(),
        });
    }
    if raw[0] != RESP_ONBOARD_EQ || raw[1] != SUB_ONBOARD_EQ_GET {
        return Err(ProtocolError::UnexpectedHeader {
            expected: (RESP_ONBOARD_EQ, SUB_ONBOARD_EQ_GET),
            actual: (raw[0], raw[1]),
        });
    }
    let profile_mask = u16::from_le_bytes([raw[2], raw[3]]);
    let eq_type = raw[4];
    let eq_index = raw[5];

    let mut bands = [WireEqBand {
        gain_byte0: 0,
        gain_byte1: 0,
        frequency_hz: 0,
        filter_type: 0,
    }; 10];
    for (i, slot) in bands.iter_mut().enumerate() {
        let base = 6 + i * 5;
        *slot = WireEqBand {
            gain_byte0: raw[base],
            gain_byte1: raw[base + 1],
            frequency_hz: u16::from_le_bytes([raw[base + 2], raw[base + 3]]),
            filter_type: raw[base + 4],
        };
    }

    Ok(OnboardEqSlot {
        profile_mask,
        eq_type,
        eq_index,
        bands,
    })
}

pub fn parse_battery_response(raw: &[u8]) -> Option<BatteryInfo> {
    if raw.len() < 4 {
        return None;
    }
    if raw[0] == RESP_RF_BATTERY && raw[1] == SUB_RF_BATTERY_GET {
        // Observed live: 51 02 <percent> <charging> ...
        return Some(BatteryInfo {
            percent: raw[2].min(100),
            charging: raw[3] != 0,
        });
    }
    if raw[0] == REPORT_NOTIFICATION && raw[1] == 0x13 {
        // Observed live: fb 13 <charging> <percent> ...
        return Some(BatteryInfo {
            charging: raw[2] != 0,
            percent: raw[3].min(100),
        });
    }
    None
}

pub fn parse_notification(raw: &[u8]) -> Option<Notification> {
    if raw.len() < 4 || raw[0] != REPORT_NOTIFICATION {
        return None;
    }
    match raw[1] {
        // Lighting brightness changed on base station
        0x05 => Some(Notification::BrightnessChanged {
            percent: brightness_raw_to_percent(raw[2]),
        }),
        // Wireless RF link status (0x0A)
        0x0A => Some(Notification::RfConnectionChanged {
            connected: raw[2] != 0,
        }),
        // Battery level update (0x13)
        0x13 => Some(Notification::BatteryChanged(BatteryInfo {
            charging: raw[2] != 0,
            percent: raw[3].min(100),
        })),
        // Game/chat mix level (0x17)
        0x17 => Some(Notification::ChatMixChanged { level: raw[2] }),
        // Playback mute status (0x18)
        0x18 => Some(Notification::PlaybackMuteChanged {
            unmuted: raw[2] != 0,
        }),
        // Playback volume level (0x19; raw 0..=20 -> 0..=100%)
        0x19 => Some(Notification::PlaybackLevelChanged {
            level: playback_volume_raw_to_percent(raw[2]),
        }),
        // Active playback EQ slot changed (0x1A)
        0x1A => Some(Notification::PlaybackEqChanged { eq_index: raw[2] }),
        // Vendor event IDs are refresh hints only. Get mute, monitoring and levels from 61 02.
        sub_id if matches!(sub_id & 0x3F, 0x0D | 0x0E | 0x10 | 0x1D) => {
            Some(Notification::MicrophoneChanged)
        }
        sub_id => Some(Notification::Other { sub_id }),
    }
}

/// Convert a 10-band dB slice into wire bands at the standard Cloud Alpha 2 Wireless frequencies.
pub fn gains_to_wire_bands(gains_db: &[f32; 10]) -> [WireEqBand; 10] {
    let mut out = [WireEqBand {
        gain_byte0: 0,
        gain_byte1: 0,
        frequency_hz: 0,
        filter_type: FILTER_TYPE_BIQUAD,
    }; 10];
    for i in 0..10 {
        out[i] = WireEqBand::from_db(ONBOARD_EQ_FREQUENCIES[i], gains_db[i]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_gain_positive_negative_and_rounding() {
        assert_eq!(encode_gain(0.0), (0x00, 0x00));
        assert_eq!(encode_gain(-0.04), (0x00, 0x00)); // avoids negative zero
        assert_eq!(encode_gain(7.0409784), (0x07, 0x00));
        assert_eq!(encode_gain(5.0055046), (0x05, 0x00));
        assert_eq!(encode_gain(2.461162), (0x02, 0x05));
        assert_eq!(encode_gain(0.9345566), (0x00, 0x09));
        assert_eq!(encode_gain(0.582263), (0x00, 0x06));
        assert_eq!(encode_gain(1.0519878), (0x01, 0x01));
        assert_eq!(encode_gain(2.2654433), (0x02, 0x03));
        assert_eq!(encode_gain(3.635474), (0x03, 0x06));
        assert_eq!(encode_gain(5.3186545), (0x05, 0x03));
        assert_eq!(encode_gain(6.8844037), (0x06, 0x09));
        assert_eq!(encode_gain(-2.0), (0x82, 0x00));
        assert_eq!(encode_gain(-1.35), (0x81, 0x04));
        // Carry edge case: 2.96 rounds to 3.0, not 2.0
        assert_eq!(encode_gain(2.96), (0x03, 0x00));
        assert_eq!(encode_gain(-2.96), (0x83, 0x00));
        // Clamping to ±8.0 dB
        assert_eq!(encode_gain(12.0), (0x08, 0x00));
        assert_eq!(encode_gain(-12.0), (0x88, 0x00));

        assert!((decode_gain(0x07, 0x00) - 7.0).abs() < 1e-6);
        assert!((decode_gain(0x82, 0x05) - (-2.5)).abs() < 1e-6);
        assert!((decode_gain(0x00, 0x00) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn parse_device_info_report() {
        let raw = hex_to_bytes(
            "1101544553543030303030310000000000000000000000000000000000000012\
             610100f003be090000be082961be0b2931000000000000000000000000000000",
        );
        let info = parse_device_info(&raw).unwrap();
        assert_eq!(info.serial, "TEST000001");
        assert_eq!(info.mcu_fw, 24873); // 0x6129
        assert_eq!(info.headset_fw, 0x3129);
        assert!(info.mcu_fw >= MIN_HW_EQ_MCU_FW);
    }

    #[test]
    fn parse_real_captured_generic_audio_and_roundtrip_set() {
        let raw = hex_to_bytes(
            "61025a0000140000000a0000800112010000003000ffff03000a000000000000\
             0000000000000000000000000000000000000000000000000000000000000000",
        );
        let mut settings = parse_generic_audio_settings(&raw).unwrap();
        assert!(!settings.microphone_muted);
        assert_eq!(settings.microphone_level, 20);
        assert_eq!(settings.sidetone_level, 10);
        assert_eq!(settings.chat_mix_level, 128);
        assert!(settings.playback_unmuted);
        assert_eq!(settings.playback_level, 18);
        assert_eq!(settings.playback_eq_index, 1);
        assert_eq!(settings.playback_total_onboard_eq, 3);
        assert_eq!(settings.playback_total_bands, 10);

        settings.playback_eq_index = 2;
        let cmd = build_set_generic_audio_settings(&settings);
        assert_eq!(cmd[0], 0x60);
        assert_eq!(cmd[1], 0x01);
        assert_eq!(cmd[3], 20);
        assert_eq!(cmd[10], 128);
        assert_eq!(cmd[11], 1);
        assert_eq!(cmd[12], 18);
        assert_eq!(cmd[13], 2);
    }

    #[test]
    fn parse_real_captured_onboard_eq_slot3_with_negative_gains() {
        let raw = hex_to_bytes(
            "6702040001038200200004810040000481007d00048100fa00040000f4010401\
             00e803040200d007040200a00f040100401f040000803e040000000000000000",
        );
        let slot = parse_onboard_eq(&raw).unwrap();
        assert_eq!(slot.profile_mask, 0x0004);
        assert_eq!(slot.eq_type, EQ_TYPE_PLAYBACK);
        assert_eq!(slot.eq_index, 3);
        let gains: Vec<f32> = slot.bands.iter().map(|b| b.gain_db()).collect();
        assert_eq!(gains, vec![-2.0, -1.0, -1.0, -1.0, 0.0, 1.0, 2.0, 2.0, 1.0, 0.0]);
        let freqs: Vec<u16> = slot.bands.iter().map(|b| b.frequency_hz).collect();
        assert_eq!(freqs, ONBOARD_EQ_FREQUENCIES.to_vec());
    }

    #[test]
    fn build_set_onboard_eq_layout() {
        let gains = [
            7.0409784, 5.0055046, 2.461162, 0.9345566, 0.582263,
            1.0519878, 2.2654433, 3.635474, 5.3186545, 6.8844037,
        ];
        let bands = gains_to_wire_bands(&gains);
        let pkt = build_set_onboard_eq(1, &bands, true).unwrap();
        assert_eq!(&pkt[0..6], &[0x66, 0x01, 0x01, 0x00, 0x01, 0x01]);
        // Band 0: +7.0 dB @ 32 Hz BiQuad
        assert_eq!(&pkt[6..11], &[0x07, 0x00, 0x20, 0x00, 0x04]);
        // Band 2: +2.5 dB @ 125 Hz BiQuad
        assert_eq!(&pkt[16..21], &[0x02, 0x05, 0x7D, 0x00, 0x04]);
        // Band 9: +6.9 dB @ 16000 Hz BiQuad
        assert_eq!(&pkt[51..56], &[0x06, 0x09, 0x80, 0x3E, 0x04]);
        // with_depop at byte 63
        assert_eq!(pkt[63], 0x01);
        assert_eq!(
            build_set_onboard_eq(0, &bands, false),
            Err(ProtocolError::InvalidSlot(0))
        );
    }

    #[test]
    fn parse_notifications_and_battery_and_errors() {
        let bat_notif = hex_to_bytes("fb13002f000000000000000000000000");
        assert_eq!(
            parse_notification(&bat_notif),
            Some(Notification::BatteryChanged(BatteryInfo {
                charging: false,
                percent: 47,
            }))
        );
        assert_eq!(
            parse_battery_response(&bat_notif),
            Some(BatteryInfo {
                charging: false,
                percent: 47,
            })
        );
        let bat_resp = hex_to_bytes("51022e001a00e60e01010a0000000000");
        assert_eq!(
            parse_battery_response(&bat_resp),
            Some(BatteryInfo {
                charging: false,
                percent: 46,
            })
        );

        let rf_on = hex_to_bytes("fb0a010000000000");
        assert_eq!(
            parse_notification(&rf_on),
            Some(Notification::RfConnectionChanged { connected: true })
        );

        let rf_resp = hex_to_bytes("5301010000000000");
        assert_eq!(parse_rf_connection_status(&rf_resp), Ok(true));

        let vol_chg = hex_to_bytes("fb19140000000000"); // 0x14 = 20 -> 100%
        assert_eq!(
            parse_notification(&vol_chg),
            Some(Notification::PlaybackLevelChanged { level: 100 })
        );
        assert_eq!(playback_volume_raw_to_percent(0), 0);
        assert_eq!(playback_volume_raw_to_percent(18), 90);
        assert_eq!(playback_volume_raw_to_percent(20), 100);
        assert_eq!(playback_volume_raw_to_percent(25), 100);
        for raw in 0..=MAX_PLAYBACK_VOLUME_RAW {
            let percent = playback_volume_raw_to_percent(raw);
            assert_eq!(playback_volume_percent_to_raw(percent), raw);
        }
        assert_eq!(playback_volume_percent_to_raw(72), 14);
        assert_eq!(playback_volume_percent_to_raw(73), 15);
        assert_eq!(playback_volume_percent_to_raw(255), MAX_PLAYBACK_VOLUME_RAW);

        let mute_chg = hex_to_bytes("fb18000000000000");
        assert_eq!(
            parse_notification(&mute_chg),
            Some(Notification::PlaybackMuteChanged { unmuted: false })
        );

        let eq_chg = hex_to_bytes("fb1a020000000000");
        assert_eq!(
            parse_notification(&eq_chg),
            Some(Notification::PlaybackEqChanged { eq_index: 2 })
        );

        assert!(matches!(
            parse_device_info(&[0x11, 0x01]),
            Err(ProtocolError::ShortReport { .. })
        ));
        assert!(matches!(
            parse_generic_audio_settings(&[0x00; 64]),
            Err(ProtocolError::UnexpectedHeader { .. })
        ));
    }

    #[test]
    fn microphone_event_ids_only_request_a_refresh() {
        // Vendor-definition fixtures. Deliberately use contradictory payloads for each hint.
        for sub in [0x0D, 0x0E, 0x10, 0x1D] {
            for flags in [0, 0x40, 0x80, 0xC0] {
                for payload in [0, 1, 0xFF] {
                    assert_eq!(
                        parse_notification(&[REPORT_NOTIFICATION, sub | flags, payload, 0]),
                        Some(Notification::MicrophoneChanged)
                    );
                }
            }
        }
        assert_eq!(
            parse_notification(&[REPORT_NOTIFICATION, 0x11, 0, 0]),
            Some(Notification::Other { sub_id: 0x11 })
        );
    }

    #[test]
    fn prompt_sound_and_station_lighting_packets() {
        let get_p = build_get_prompt_sound();
        assert_eq!(&get_p[0..2], &[0x62, 0x02]);
        let set_voice = build_set_prompt_sound(PromptSoundMode::Voice);
        assert_eq!(&set_voice[0..3], &[0x62, 0x01, 0x01]);
        let live_tone = hex_to_bytes("6302000000000000");
        assert_eq!(parse_prompt_sound(&live_tone), Ok(PromptSoundMode::Tone));
        let live_voice = hex_to_bytes("6302010000000000");
        assert_eq!(parse_prompt_sound(&live_voice), Ok(PromptSoundMode::Voice));

        let live_br = hex_to_bytes("41020c0000000000");
        assert_eq!(parse_led_brightness(&live_br), Ok(5));
        let set_br_zero = build_set_led_brightness(0);
        assert_eq!(&set_br_zero[0..5], &[0x40, 0x01, 0x00, 0x00, 0x00]);
        let set_br_full = build_set_led_brightness(100);
        assert_eq!(&set_br_full[0..5], &[0x40, 0x01, 0x00, 0x00, 0xFF]);

        let preset_off = build_set_lighting_preset_mode(
            1,
            LightingPresetMode::TurnOff,
            0,
            0,
            0,
            [0, 0, 0],
        );
        assert_eq!(&preset_off[0..12], &[0x42, 0x02, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0]);

        let mut btns = [[0u8; 3]; STATION_BUTTON_COUNT];
        btns[0] = [255, 0, 0];
        btns[5] = [0, 0, 255];
        let seq = build_button_frame_light_sequence(&btns);
        // Profile 2 (0x02, 0x00), frames=1, total_packets=1, scenarios=0
        assert_eq!(&seq[0][0..8], &[0x44, 0x03, 0x01, 0x01, 0x00, 0x02, 0x00, 0x00]);
        // Button 1 = pure red (255, 0, 0); Button 2 (off) = (0, 0, 1) workaround
        assert_eq!(&seq[1][0..10], &[0x44, 0x04, 0x00, 0x00, 255, 0, 0, 0, 0, 1]);
        // Button 6 = pure blue (0, 0, 255)
        assert_eq!(&seq[1][19..22], &[0, 0, 255]);
        // Commit on Profile 2 (0x02, 0x00) with mode=6 (CustomFrame)
        assert_eq!(&seq[2][0..5], &[0x42, 0x02, 0x02, 0x00, 0x06]);

        // Profile 1 (21-LED Volume Control Rotary Knob) multi-frame lighting sequence
        let mut ring_frame = [[0u8; 3]; STATION_RING_LED_COUNT];
        ring_frame[0] = [255, 0, 0];
        ring_frame[20] = [0, 255, 0];
        let ring_seq = build_ring_frame_light_sequence(&[ring_frame, ring_frame], 120);
        assert_eq!(ring_seq.len(), 6); // 1 cfg + 4 data + 1 commit
        assert_eq!(&ring_seq[0][0..8], &[0x44, 0x03, 0x02, 0x04, 0x00, 0x01, 0x00, 0x00]);
        assert_eq!(&ring_seq[1][0..7], &[0x44, 0x04, 0x00, 0x00, 255, 0, 0]);
        assert_eq!(&ring_seq[2][0..7], &[0x44, 0x04, 0x01, 0x00, 0, 255, 0]);
        assert_eq!(&ring_seq[3][0..4], &[0x44, 0x04, 0x02, 0x00]);
        assert_eq!(&ring_seq[4][0..4], &[0x44, 0x04, 0x03, 0x00]);
        assert_eq!(&ring_seq[5][0..7], &[0x42, 0x02, 0x01, 0x00, 0x06, 120, 0]);

        // Linear gamma keeps pure primaries exact and removes pink tint from crimson
        assert_eq!(srgb_to_linear_led([255, 0, 0]), [255, 0, 0]);
        assert_eq!(srgb_to_linear_led([0, 255, 0]), [0, 255, 0]);
        assert_eq!(srgb_to_linear_led([0, 0, 255]), [0, 0, 255]);
        assert_eq!(srgb_to_linear_led([255, 255, 255]), [255, 255, 255]);
        let crimson = srgb_to_linear_led([239, 35, 60]);
        assert!(crimson[0] > 200 && crimson[1] < 10 && crimson[2] < 15);
    }

    #[test]
    fn chat_mix_conversions_cover_all_11_positions_and_reject_invalid_values() {
        let expected = [
            (123u8, -5i8, "Game -5"),
            (124, -4, "Game -4"),
            (125, -3, "Game -3"),
            (126, -2, "Game -2"),
            (127, -1, "Game -1"),
            (128, 0, "Centered (0)"),
            (129, 1, "Chat +1"),
            (130, 2, "Chat +2"),
            (131, 3, "Chat +3"),
            (132, 4, "Chat +4"),
            (133, 5, "Chat +5"),
        ];
        for (raw, step, label) in expected {
            assert_eq!(chat_mix_raw_to_step(raw), Ok(step));
            assert_eq!(chat_mix_step_to_raw(step), Ok(raw));
            assert_eq!(format_chat_mix_step(step), label);
            assert_eq!(format_chat_mix_raw(raw).as_deref(), Some(label));
        }

        for invalid_raw in [0u8, 122, 134, 255] {
            assert_eq!(
                chat_mix_raw_to_step(invalid_raw),
                Err(ProtocolError::InvalidChatMixRaw(invalid_raw))
            );
            assert_eq!(format_chat_mix_raw(invalid_raw), None);
        }
        for invalid_step in [i8::MIN, -6, 6, i8::MAX] {
            assert_eq!(
                chat_mix_step_to_raw(invalid_step),
                Err(ProtocolError::InvalidChatMixStep(invalid_step))
            );
        }
    }

    #[test]
    fn parse_real_captured_general_key_pages_and_build_write_sequence() {
        // Sanitized hardware captures from Cloud Alpha 2 Wireless (VID_03F0&PID_08BE, FF13:FF00),
        // observed 2026-12-14 on factory default station bindings (18 records across 2 pages).
        let pages_reply = hex_to_bytes(
            "21 03 00 12 00 00 00 00 00 00 00 00 00 00 00 00 \
             00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 \
             00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 \
             00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00",
        );
        let page0_reply = hex_to_bytes(
            "21 04 00 00 05 01 20 00 05 01 00 01 05 01 00 03 \
             05 02 30 00 05 02 00 01 05 02 3f 03 05 03 40 00 \
             05 03 00 01 05 03 43 03 05 04 13 00 05 04 00 01 \
             05 04 00 03 05 05 50 00 05 05 00 01 05 05 00 03",
        );
        let page1_reply = hex_to_bytes(
            "21 04 01 00 03 06 cd 00 03 06 b5 01 03 06 b6 03 \
             00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 \
             00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 \
             00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00",
        );

        let info = parse_general_key_pages(&pages_reply).unwrap();
        assert_eq!(info.reported_pages, 0);
        assert_eq!(info.total_assignments, 18);
        assert_eq!(info.effective_pages(), 2);

        let p0 = parse_general_key_page(&page0_reply, 0, 15).unwrap();
        let p1 = parse_general_key_page(&page1_reply, 1, 3).unwrap();
        assert_eq!(p0.len(), 15);
        assert_eq!(p1.len(), 3);
        assert_eq!(p0[0], [0x05, 0x01, 0x20, 0x00]); // K1 Tap: Mic gain page
        assert_eq!(p0[5], [0x05, 0x02, 0x3F, 0x03]); // K2 Hold: Center Game/Chat
        assert_eq!(p0[8], [0x05, 0x03, 0x43, 0x03]); // K3 Hold: Toggle sidetone
        assert_eq!(p0[9], [0x05, 0x04, 0x13, 0x00]); // K4 Tap: Playback mute
        assert_eq!(p1[0], [0x03, 0x06, 0xCD, 0x00]); // K6 Tap: Play/Pause
        assert_eq!(p1[1], [0x03, 0x06, 0xB5, 0x01]); // K6 Double: Next Track
        assert_eq!(p1[2], [0x03, 0x06, 0xB6, 0x03]); // K6 Hold: Prev Track

        // Build setup + page 0 + page 1 write reports and verify header/payload bytes.
        let setup = build_set_general_key_setup(0, GENERAL_KEY_LAYER_BASE, 18).unwrap();
        assert_eq!(&setup[0..7], &[0x20, 0x01, 0x00, 0x00, 0x02, 0x01, 0x12]);
        let write0 = build_set_general_key_page(0, &p0);
        assert_eq!(&write0[0..4], &[0x20, 0x02, 0x00, 0x00]);
        assert_eq!(&write0[4..64], &page0_reply[4..64]);
        let write1 = build_set_general_key_page(1, &p1);
        assert_eq!(&write1[0..4], &[0x20, 0x02, 0x01, 0x00]);
        assert_eq!(&write1[4..16], &page1_reply[4..16]);

        // Captured 21 02 page acknowledgement validation.
        let ack0 = [0x21, 0x02, 0x00, 0x00];
        assert!(parse_set_general_key_page_ack(&ack0, 0).is_ok());
        assert!(matches!(
            parse_set_general_key_page_ack(&ack0, 1),
            Err(ProtocolError::GeneralKeyPageMismatch { expected: 1, actual: 0 })
        ));
        let err_ack = [0x21, 0x02, 0x00, 0x05];
        assert!(matches!(
            parse_set_general_key_page_ack(&err_ack, 0),
            Err(ProtocolError::GeneralKeyStatusError { sub_id: 0x02, status: 0x05 })
        ));
    }

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        let clean: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
        (0..clean.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap())
            .collect()
    }
}

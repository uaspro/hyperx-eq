//! Cloud Alpha 2 Wireless base station hardware button assignment codec, per-device backup,
//! and verified full-table read-modify-write transport (`0x20` / `0x21` on `03F0:08BE`, `FF13:FF00`).
//!
//! Hardware verification on Cloud Alpha 2 Wireless confirmed:
//! - The station stores 18 × 4-byte definitions (`6 keys × 3 gestures`: Tap `0x00`, Double `0x01`,
//!   Hold `0x03`) across 2 pages (`15` + `3` records).
//! - Writing fewer records than the full table zeroes out trailing entries in hardware, so every
//!   write and restore performs a full-table read-modify-write, verifies `21 02 <page> 00` per
//!   page, and confirms the result with a full readback.
//! - Global MCU reset (`0x20 0x05`) is never issued; single-key and all-six restores rewrite only
//!   the verified general-key table so onboard EQ slots, lighting, pairing, and firmware stay intact.

use crate::hid::{HidError, HidTransport};
use crate::profiles::{device_fingerprint, device_tag};
use crate::protocol::{
    GENERAL_KEY_DEFS_PER_PAGE, GENERAL_KEY_LAYER_BASE, GENERAL_KEY_PROFILE_DEFAULT,
    GENERAL_KEY_RECORD_LEN, MIN_HW_EQ_MCU_FW, ProtocolError, RESP_GENERAL_KEY,
    STATION_BUTTON_COUNT, SUB_GENERAL_KEY_DATA, SUB_GENERAL_KEY_GET_DATA,
    SUB_GENERAL_KEY_GET_PAGES, build_get_general_key_page, build_get_general_key_pages,
    build_set_general_key_page, build_set_general_key_setup, parse_general_key_page,
    parse_general_key_pages, parse_set_general_key_page_ack,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Physical separation notice between the 6 base station keys and the headset mic control.
pub const CENTER_MIC_CONTROL_NOTE: &str =
    "Each key has a Tap, Double and Hold action. The mic control on the headset is separate.";

/// Wire function types observed on Cloud Alpha 2 Wireless (`0x20` / `0x21`).
pub const FUNC_TYPE_KEYBOARD: u8 = 0x02;
pub const FUNC_TYPE_CONSUMER: u8 = 0x03;
pub const FUNC_TYPE_EXTRA: u8 = 0x04;
pub const FUNC_TYPE_MEDIADAC: u8 = 0x05;

/// Gesture trigger bytes observed on Cloud Alpha 2 Wireless base station keys.
pub const TRIGGER_TAP: u8 = 0x00;
pub const TRIGGER_DOUBLE: u8 = 0x01;
pub const TRIGGER_HOLD: u8 = 0x03;

/// Exact 18-entry factory table captured from Cloud Alpha 2 Wireless (`03F0:08BE`, 2026-12-14).
pub const FACTORY_STATION_RECORDS: [[u8; GENERAL_KEY_RECORD_LEN]; 18] = [
    // Key 1 (Top left — Mic gain)
    [FUNC_TYPE_MEDIADAC, 0x01, 0x20, TRIGGER_TAP],
    [FUNC_TYPE_MEDIADAC, 0x01, 0x00, TRIGGER_DOUBLE],
    [FUNC_TYPE_MEDIADAC, 0x01, 0x00, TRIGGER_HOLD],
    // Key 2 (Top center — Game/Chat, Hold = Center 128)
    [FUNC_TYPE_MEDIADAC, 0x02, 0x30, TRIGGER_TAP],
    [FUNC_TYPE_MEDIADAC, 0x02, 0x00, TRIGGER_DOUBLE],
    [FUNC_TYPE_MEDIADAC, 0x02, 0x3F, TRIGGER_HOLD],
    // Key 3 (Top right — Sidetone, Hold = Toggle monitoring)
    [FUNC_TYPE_MEDIADAC, 0x03, 0x40, TRIGGER_TAP],
    [FUNC_TYPE_MEDIADAC, 0x03, 0x00, TRIGGER_DOUBLE],
    [FUNC_TYPE_MEDIADAC, 0x03, 0x43, TRIGGER_HOLD],
    // Key 4 (Bottom left — Playback mute)
    [FUNC_TYPE_MEDIADAC, 0x04, 0x13, TRIGGER_TAP],
    [FUNC_TYPE_MEDIADAC, 0x04, 0x00, TRIGGER_DOUBLE],
    [FUNC_TYPE_MEDIADAC, 0x04, 0x00, TRIGGER_HOLD],
    // Key 5 (Bottom center — EQ select page)
    [FUNC_TYPE_MEDIADAC, 0x05, 0x50, TRIGGER_TAP],
    [FUNC_TYPE_MEDIADAC, 0x05, 0x00, TRIGGER_DOUBLE],
    [FUNC_TYPE_MEDIADAC, 0x05, 0x00, TRIGGER_HOLD],
    // Key 6 (Bottom right — Play/Pause, Double = Next, Hold = Previous)
    [FUNC_TYPE_CONSUMER, 0x06, 0xCD, TRIGGER_TAP],
    [FUNC_TYPE_CONSUMER, 0x06, 0xB5, TRIGGER_DOUBLE],
    [FUNC_TYPE_CONSUMER, 0x06, 0xB6, TRIGGER_HOLD],
];

/// Whether an action runs inside the headset/station firmware or requires the HyperX EQ tray daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionHostDependency {
    /// Handled by the headset/base station itself; continues working when HyperX EQ is closed.
    OnboardHardware,
    /// Handled on the PC by HyperX EQ; requires the background tray service to be running.
    RequiresAppTray,
}

impl ActionHostDependency {
    pub fn badge(self) -> &'static str {
        match self {
            Self::OnboardHardware => "Saved in the base station. Works without the app.",
            Self::RequiresAppTray => "Works anywhere while HyperX EQ runs in the tray.",
        }
    }
}

/// Static description of one physical Cloud Alpha 2 Wireless base station button (`K1`–`K6`).
///
/// Order follows the verified MediaDAC source layout: top row left-to-right (`K1`–`K3`),
/// then bottom row left-to-right (`K4`–`K6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StationKeyInfo {
    pub index: usize,
    pub number: u8,
    pub position: &'static str,
    pub factory_short_label: &'static str,
    pub factory_tap: &'static str,
    pub factory_double: Option<&'static str>,
    pub factory_hold: Option<&'static str>,
}

pub const STATION_KEYS: [StationKeyInfo; STATION_BUTTON_COUNT] = [
    StationKeyInfo {
        index: 0,
        number: 1,
        position: "Top left",
        factory_short_label: "Mic gain",
        factory_tap: "Mic gain mode",
        factory_double: None,
        factory_hold: None,
    },
    StationKeyInfo {
        index: 1,
        number: 2,
        position: "Top center",
        factory_short_label: "Game/Chat",
        factory_tap: "Game/Chat mode",
        factory_double: None,
        factory_hold: Some("Center Game/Chat (128)"),
    },
    StationKeyInfo {
        index: 2,
        number: 3,
        position: "Top right",
        factory_short_label: "Sidetone",
        factory_tap: "Sidetone mode",
        factory_double: None,
        factory_hold: Some("Toggle monitoring"),
    },
    StationKeyInfo {
        index: 3,
        number: 4,
        position: "Bottom left",
        factory_short_label: "Mute",
        factory_tap: "Playback mute",
        factory_double: None,
        factory_hold: None,
    },
    StationKeyInfo {
        index: 4,
        number: 5,
        position: "Bottom center",
        factory_short_label: "EQ",
        factory_tap: "EQ select mode",
        factory_double: None,
        factory_hold: None,
    },
    StationKeyInfo {
        index: 5,
        number: 6,
        position: "Bottom right",
        factory_short_label: "Play",
        factory_tap: "Play / Pause",
        factory_double: Some("Next track"),
        factory_hold: Some("Previous track"),
    },
];

pub fn station_key_info(number: u8) -> Option<&'static StationKeyInfo> {
    if !(1..=STATION_BUTTON_COUNT as u8).contains(&number) {
        return None;
    }
    Some(&STATION_KEYS[number as usize - 1])
}

/// Hardware gesture slot for each base station key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StationGesture {
    Tap,
    DoubleTap,
    Hold,
    Other(u8),
}

pub const STANDARD_GESTURES: [StationGesture; 3] = [
    StationGesture::Tap,
    StationGesture::DoubleTap,
    StationGesture::Hold,
];

impl StationGesture {
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Tap => TRIGGER_TAP,
            Self::DoubleTap => TRIGGER_DOUBLE,
            Self::Hold => TRIGGER_HOLD,
            Self::Other(b) => b,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Tap => "Tap",
            Self::DoubleTap => "Double",
            Self::Hold => "Hold",
            Self::Other(_) => "Other",
        }
    }
}

/// Verified native MediaDAC base-station destination codes (`function_type = 0x05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaDacAction {
    PlaybackVolumePage,
    PlaybackVolumeUp,
    PlaybackVolumeDown,
    PlaybackMute,
    MicGainPage,
    MicVolumeUp,
    MicVolumeDown,
    MicMute,
    MicAdvanced,
    ChatMixPage,
    ChatMixGameUp,
    ChatMixChatUp,
    ChatMixCenter,
    SidetonePage,
    SidetoneUp,
    SidetoneDown,
    SidetoneToggle,
    EqSelectPage,
    EqSlot1,
    EqSlot2,
    EqSlot3,
    BrightnessPage,
    VuMeterMic,
    VuMeterPlayback,
    BluetoothVolumePage,
    BluetoothPlayPause,
}

pub const CURATED_MEDIADAC_ACTIONS: &[MediaDacAction] = &[
    MediaDacAction::MicGainPage,
    MediaDacAction::MicMute,
    MediaDacAction::MicVolumeUp,
    MediaDacAction::MicVolumeDown,
    MediaDacAction::ChatMixPage,
    MediaDacAction::ChatMixGameUp,
    MediaDacAction::ChatMixChatUp,
    MediaDacAction::ChatMixCenter,
    MediaDacAction::SidetonePage,
    MediaDacAction::SidetoneToggle,
    MediaDacAction::SidetoneUp,
    MediaDacAction::SidetoneDown,
    MediaDacAction::PlaybackMute,
    MediaDacAction::PlaybackVolumePage,
    MediaDacAction::PlaybackVolumeUp,
    MediaDacAction::PlaybackVolumeDown,
    MediaDacAction::EqSelectPage,
    MediaDacAction::EqSlot1,
    MediaDacAction::EqSlot2,
    MediaDacAction::EqSlot3,
    MediaDacAction::BrightnessPage,
    MediaDacAction::BluetoothVolumePage,
    MediaDacAction::BluetoothPlayPause,
];

impl MediaDacAction {
    pub const fn code(self) -> u8 {
        match self {
            Self::PlaybackVolumePage => 0x10,
            Self::PlaybackVolumeUp => 0x11,
            Self::PlaybackVolumeDown => 0x12,
            Self::PlaybackMute => 0x13,
            Self::MicGainPage => 0x20,
            Self::MicVolumeUp => 0x21,
            Self::MicVolumeDown => 0x22,
            Self::MicMute => 0x23,
            Self::MicAdvanced => 0x24,
            Self::ChatMixPage => 0x30,
            Self::ChatMixGameUp => 0x31,
            Self::ChatMixChatUp => 0x32,
            Self::ChatMixCenter => 0x3F,
            Self::SidetonePage => 0x40,
            Self::SidetoneUp => 0x41,
            Self::SidetoneDown => 0x42,
            Self::SidetoneToggle => 0x43,
            Self::EqSelectPage => 0x50,
            Self::EqSlot1 => 0x51,
            Self::EqSlot2 => 0x52,
            Self::EqSlot3 => 0x53,
            Self::BrightnessPage => 0x60,
            Self::VuMeterMic => 0x61,
            Self::VuMeterPlayback => 0x62,
            Self::BluetoothVolumePage => 0x71,
            Self::BluetoothPlayPause => 0x72,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0x10 => Self::PlaybackVolumePage,
            0x11 => Self::PlaybackVolumeUp,
            0x12 => Self::PlaybackVolumeDown,
            0x13 => Self::PlaybackMute,
            0x20 => Self::MicGainPage,
            0x21 => Self::MicVolumeUp,
            0x22 => Self::MicVolumeDown,
            0x23 => Self::MicMute,
            0x24 => Self::MicAdvanced,
            0x30 => Self::ChatMixPage,
            0x31 => Self::ChatMixGameUp,
            0x32 => Self::ChatMixChatUp,
            0x3F => Self::ChatMixCenter,
            0x40 => Self::SidetonePage,
            0x41 => Self::SidetoneUp,
            0x42 => Self::SidetoneDown,
            0x43 => Self::SidetoneToggle,
            0x50 => Self::EqSelectPage,
            0x51 => Self::EqSlot1,
            0x52 => Self::EqSlot2,
            0x53 => Self::EqSlot3,
            0x60 => Self::BrightnessPage,
            0x61 => Self::VuMeterMic,
            0x62 => Self::VuMeterPlayback,
            0x71 => Self::BluetoothVolumePage,
            0x72 => Self::BluetoothPlayPause,
            _ => return None,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::PlaybackVolumePage => "Volume mode",
            Self::PlaybackVolumeUp => "Volume up",
            Self::PlaybackVolumeDown => "Volume down",
            Self::PlaybackMute => "Playback mute",
            Self::MicGainPage => "Mic gain mode",
            Self::MicVolumeUp => "Mic gain up",
            Self::MicVolumeDown => "Mic gain down",
            Self::MicMute => "Mic mute",
            Self::MicAdvanced => "Mic advanced",
            Self::ChatMixPage => "Game/Chat mode",
            Self::ChatMixGameUp => "Mix: toward Game",
            Self::ChatMixChatUp => "Mix: toward Chat",
            Self::ChatMixCenter => "Center Game/Chat",
            Self::SidetonePage => "Sidetone mode",
            Self::SidetoneUp => "Sidetone up",
            Self::SidetoneDown => "Sidetone down",
            Self::SidetoneToggle => "Toggle sidetone",
            Self::EqSelectPage => "EQ select mode",
            Self::EqSlot1 => "EQ Slot 1",
            Self::EqSlot2 => "EQ Slot 2",
            Self::EqSlot3 => "EQ Slot 3",
            Self::BrightnessPage => "Brightness mode",
            Self::VuMeterMic => "VU meter (mic)",
            Self::VuMeterPlayback => "VU meter (audio)",
            Self::BluetoothVolumePage => "Bluetooth volume",
            Self::BluetoothPlayPause => "Bluetooth play/pause",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::PlaybackVolumePage => "Volume",
            Self::PlaybackVolumeUp => "Vol +",
            Self::PlaybackVolumeDown => "Vol -",
            Self::PlaybackMute => "Mute",
            Self::MicGainPage => "Mic gain",
            Self::MicVolumeUp => "Mic +",
            Self::MicVolumeDown => "Mic -",
            Self::MicMute => "Mic mute",
            Self::MicAdvanced => "Mic adv",
            Self::ChatMixPage => "Game/Chat",
            Self::ChatMixGameUp => "Game +",
            Self::ChatMixChatUp => "Chat +",
            Self::ChatMixCenter => "Mix 0",
            Self::SidetonePage => "Sidetone",
            Self::SidetoneUp => "Side +",
            Self::SidetoneDown => "Side -",
            Self::SidetoneToggle => "Monitor",
            Self::EqSelectPage => "EQ",
            Self::EqSlot1 => "EQ 1",
            Self::EqSlot2 => "EQ 2",
            Self::EqSlot3 => "EQ 3",
            Self::BrightnessPage => "Bright",
            Self::VuMeterMic => "VU Mic",
            Self::VuMeterPlayback => "VU Out",
            Self::BluetoothVolumePage => "BT Vol",
            Self::BluetoothPlayPause => "BT Play",
        }
    }
}

/// Verified onboard USB HID Consumer Control actions (`function_type = 0x03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConsumerAction {
    PlayPause,
    NextTrack,
    PrevTrack,
    Stop,
    SystemMute,
    VolumeUp,
    VolumeDown,
}

pub const ALL_CONSUMER_ACTIONS: &[ConsumerAction] = &[
    ConsumerAction::PlayPause,
    ConsumerAction::NextTrack,
    ConsumerAction::PrevTrack,
    ConsumerAction::Stop,
    ConsumerAction::SystemMute,
    ConsumerAction::VolumeUp,
    ConsumerAction::VolumeDown,
];

impl ConsumerAction {
    pub const fn code(self) -> u8 {
        match self {
            Self::PlayPause => 0xCD,
            Self::NextTrack => 0xB5,
            Self::PrevTrack => 0xB6,
            Self::Stop => 0xB7,
            Self::SystemMute => 0xE2,
            Self::VolumeUp => 0xE9,
            Self::VolumeDown => 0xEA,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0xCD => Self::PlayPause,
            0xB5 => Self::NextTrack,
            0xB6 => Self::PrevTrack,
            0xB7 => Self::Stop,
            0xE2 => Self::SystemMute,
            0xE9 => Self::VolumeUp,
            0xEA => Self::VolumeDown,
            _ => return None,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::PlayPause => "Play / Pause",
            Self::NextTrack => "Next track",
            Self::PrevTrack => "Previous track",
            Self::Stop => "Stop media",
            Self::SystemMute => "System mute",
            Self::VolumeUp => "System vol up",
            Self::VolumeDown => "System vol down",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::PlayPause => "Play",
            Self::NextTrack => "Next",
            Self::PrevTrack => "Prev",
            Self::Stop => "Stop",
            Self::SystemMute => "Sys mute",
            Self::VolumeUp => "Sys +",
            Self::VolumeDown => "Sys -",
        }
    }
}

/// Curated USB HID Keyboard usage codes (`function_type = 0x02`).
///
/// Includes `F13`–`F24` (0x68..=0x73), which are ideal conflict-free triggers for HyperX EQ's
/// PC Global Shortcuts or external desktop tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HidKeyboardKey(pub u8);

pub const CURATED_KEYBOARD_KEYS: &[(u8, &str)] = &[
    (0x68, "F13"),
    (0x69, "F14"),
    (0x6A, "F15"),
    (0x6B, "F16"),
    (0x6C, "F17"),
    (0x6D, "F18"),
    (0x6E, "F19"),
    (0x6F, "F20"),
    (0x70, "F21"),
    (0x71, "F22"),
    (0x72, "F23"),
    (0x73, "F24"),
    (0x3A, "F1"),
    (0x3B, "F2"),
    (0x3C, "F3"),
    (0x3D, "F4"),
    (0x3E, "F5"),
    (0x3F, "F6"),
    (0x40, "F7"),
    (0x41, "F8"),
    (0x42, "F9"),
    (0x43, "F10"),
    (0x44, "F11"),
    (0x45, "F12"),
    (0x2C, "Space"),
    (0x28, "Enter"),
    (0x29, "Esc"),
    (0x2B, "Tab"),
    (0x49, "Insert"),
    (0x4C, "Delete"),
    (0x4A, "Home"),
    (0x4D, "End"),
    (0x4B, "Page Up"),
    (0x4E, "Page Down"),
];

impl HidKeyboardKey {
    pub fn label(self) -> String {
        if let Some((_, name)) = CURATED_KEYBOARD_KEYS.iter().find(|&&(c, _)| c == self.0) {
            return format!("Key {name}");
        }
        if (0x04..=0x1D).contains(&self.0) {
            let ch = (b'A' + (self.0 - 0x04)) as char;
            return format!("Key {ch}");
        }
        if (0x1E..=0x26).contains(&self.0) {
            let ch = (b'1' + (self.0 - 0x1E)) as char;
            return format!("Key {ch}");
        }
        if self.0 == 0x27 {
            return "Key 0".to_owned();
        }
        format!("HID Key 0x{:02X}", self.0)
    }

    pub fn short_label(self) -> String {
        if let Some((_, name)) = CURATED_KEYBOARD_KEYS.iter().find(|&&(c, _)| c == self.0) {
            return (*name).to_owned();
        }
        if (0x04..=0x1D).contains(&self.0) {
            return ((b'A' + (self.0 - 0x04)) as char).to_string();
        }
        if (0x1E..=0x26).contains(&self.0) {
            return ((b'1' + (self.0 - 0x1E)) as char).to_string();
        }
        if self.0 == 0x27 {
            return "0".to_owned();
        }
        format!("0x{:02X}", self.0)
    }
}

/// Decoded action for one `(key, gesture)` slot; preserves unrecognized wire tuples losslessly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StationAction {
    None,
    MediaDac(MediaDacAction),
    Consumer(ConsumerAction),
    Keyboard(HidKeyboardKey),
    Disabled,
    Unknown { function_type: u8, code: u8 },
}

impl StationAction {
    pub fn from_wire(function_type: u8, code: u8) -> Self {
        match function_type {
            FUNC_TYPE_MEDIADAC if code == 0x00 => Self::None,
            FUNC_TYPE_MEDIADAC => MediaDacAction::from_code(code)
                .map(Self::MediaDac)
                .unwrap_or(Self::Unknown {
                    function_type,
                    code,
                }),
            FUNC_TYPE_CONSUMER => ConsumerAction::from_code(code)
                .map(Self::Consumer)
                .unwrap_or(Self::Unknown {
                    function_type,
                    code,
                }),
            FUNC_TYPE_KEYBOARD if code != 0 => Self::Keyboard(HidKeyboardKey(code)),
            FUNC_TYPE_EXTRA if code == 0x00 => Self::Disabled,
            _ => Self::Unknown {
                function_type,
                code,
            },
        }
    }

    pub fn to_wire(self) -> (u8, u8) {
        match self {
            Self::None => (FUNC_TYPE_MEDIADAC, 0x00),
            Self::MediaDac(m) => (FUNC_TYPE_MEDIADAC, m.code()),
            Self::Consumer(c) => (FUNC_TYPE_CONSUMER, c.code()),
            Self::Keyboard(k) => (FUNC_TYPE_KEYBOARD, k.0),
            Self::Disabled => (FUNC_TYPE_EXTRA, 0x00),
            Self::Unknown {
                function_type,
                code,
            } => (function_type, code),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::None => "None (unassigned)".to_owned(),
            Self::MediaDac(m) => m.label().to_owned(),
            Self::Consumer(c) => c.label().to_owned(),
            Self::Keyboard(k) => k.label(),
            Self::Disabled => "Disabled".to_owned(),
            Self::Unknown {
                function_type,
                code,
            } => format!("Unknown (0x{function_type:02X}:0x{code:02X})"),
        }
    }

    pub fn short_label(self) -> String {
        match self {
            Self::None => "None".to_owned(),
            Self::MediaDac(m) => m.short_label().to_owned(),
            Self::Consumer(c) => c.short_label().to_owned(),
            Self::Keyboard(k) => k.short_label(),
            Self::Disabled => "Off".to_owned(),
            Self::Unknown {
                function_type,
                code,
            } => format!("{function_type:02X}:{code:02X}"),
        }
    }
}

/// Lossless 4-byte wire record `[function_type, source_key, code, trigger]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StationKeyRecord {
    pub raw: [u8; GENERAL_KEY_RECORD_LEN],
}

impl StationKeyRecord {
    pub const fn from_raw(raw: [u8; GENERAL_KEY_RECORD_LEN]) -> Self {
        Self { raw }
    }

    pub fn from_parts(key_number: u8, gesture: StationGesture, action: StationAction) -> Self {
        let (func_type, code) = action.to_wire();
        Self {
            raw: [func_type, key_number, code, gesture.to_byte()],
        }
    }

    pub const fn source_key(self) -> u8 {
        self.raw[1]
    }

    pub const fn trigger_byte(self) -> u8 {
        self.raw[3]
    }

    pub fn action(self) -> StationAction {
        StationAction::from_wire(self.raw[0], self.raw[2])
    }
}

/// Complete general-key assignment table read from or written to the base station.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationButtonTable {
    pub records: Vec<StationKeyRecord>,
}

impl StationButtonTable {
    pub fn factory_default() -> Self {
        Self {
            records: FACTORY_STATION_RECORDS
                .iter()
                .copied()
                .map(StationKeyRecord::from_raw)
                .collect(),
        }
    }

    pub fn from_raw_records(raw: Vec<[u8; GENERAL_KEY_RECORD_LEN]>) -> Self {
        Self {
            records: raw.into_iter().map(StationKeyRecord::from_raw).collect(),
        }
    }

    pub fn to_raw_records(&self) -> Vec<[u8; GENERAL_KEY_RECORD_LEN]> {
        self.records.iter().map(|r| r.raw).collect()
    }

    /// Validate structural integrity before writing: non-empty, valid key range `1..=6`,
    /// and no duplicate `(source_key, trigger_byte)` entries.
    pub fn validate(&self) -> Result<(), ButtonProtocolError> {
        if self.records.is_empty() || self.records.len() > u8::MAX as usize {
            return Err(ButtonProtocolError::InvalidTable(format!(
                "Expected 1..=255 key records, got {}",
                self.records.len()
            )));
        }
        let mut seen: HashSet<(u8, u8)> = HashSet::with_capacity(self.records.len());
        for rec in &self.records {
            let key = rec.source_key();
            if !(1..=STATION_BUTTON_COUNT as u8).contains(&key) {
                return Err(ButtonProtocolError::InvalidKeyNumber(key));
            }
            let pair = (key, rec.trigger_byte());
            if !seen.insert(pair) {
                return Err(ButtonProtocolError::DuplicateSourceGesture {
                    key,
                    trigger: rec.trigger_byte(),
                });
            }
        }
        Ok(())
    }

    pub fn get(&self, key_number: u8, gesture: StationGesture) -> Option<StationKeyRecord> {
        let trigger = gesture.to_byte();
        self.records
            .iter()
            .copied()
            .find(|r| r.source_key() == key_number && r.trigger_byte() == trigger)
    }

    /// Update only `(key_number, gesture)` while preserving every other key, gesture, and unknown record.
    pub fn set(
        &mut self,
        key_number: u8,
        gesture: StationGesture,
        action: StationAction,
    ) -> Result<(), ButtonProtocolError> {
        if station_key_info(key_number).is_none() {
            return Err(ButtonProtocolError::InvalidKeyNumber(key_number));
        }
        let updated = StationKeyRecord::from_parts(key_number, gesture, action);
        if let Some(slot) = self
            .records
            .iter_mut()
            .find(|r| r.source_key() == key_number && r.trigger_byte() == gesture.to_byte())
        {
            *slot = updated;
        } else {
            self.records.push(updated);
        }
        Ok(())
    }

    /// Replace only `key_number`'s records from `source`, preserving all other 5 keys intact.
    pub fn restore_key_from(
        &mut self,
        key_number: u8,
        source: &StationButtonTable,
    ) -> Result<(), ButtonProtocolError> {
        if station_key_info(key_number).is_none() {
            return Err(ButtonProtocolError::InvalidKeyNumber(key_number));
        }
        let replacement: Vec<StationKeyRecord> = source
            .records
            .iter()
            .copied()
            .filter(|r| r.source_key() == key_number)
            .collect();
        if replacement.is_empty() {
            return Err(ButtonProtocolError::InvalidTable(format!(
                "Restore source contains no records for Key {key_number}"
            )));
        }
        // Replace in-place where matching triggers exist to preserve wire ordering.
        for rep in &replacement {
            if let Some(existing) = self
                .records
                .iter_mut()
                .find(|r| r.source_key() == key_number && r.trigger_byte() == rep.trigger_byte())
            {
                *existing = *rep;
            } else {
                self.records.push(*rep);
            }
        }
        // Remove any extra triggers for `key_number` not present in `source`.
        let allowed_triggers: HashSet<u8> = replacement.iter().map(|r| r.trigger_byte()).collect();
        self.records.retain(|r| {
            r.source_key() != key_number || allowed_triggers.contains(&r.trigger_byte())
        });
        self.validate()
    }

    /// Short display label for the station diagram button face (uses confirmed Tap action).
    pub fn button_face_label(&self, key_number: u8) -> String {
        if let Some(rec) = self.get(key_number, StationGesture::Tap) {
            let act = rec.action();
            if act != StationAction::None {
                return act.short_label();
            }
        }
        station_key_info(key_number)
            .map(|k| k.factory_short_label.to_owned())
            .unwrap_or_else(|| format!("K{key_number}"))
    }

    /// Suggest which physical key (`1..=6`) currently carries a Mic Mute action for HX-04 indicator sync.
    pub fn suggested_mic_mute_key(&self) -> Option<u8> {
        self.records
            .iter()
            .find(|r| r.action() == StationAction::MediaDac(MediaDacAction::MicMute))
            .map(|r| r.source_key())
    }

    /// Suggest which physical key (`1..=6`) currently carries a Sidetone action for HX-04 indicator sync.
    pub fn suggested_sidetone_key(&self) -> Option<u8> {
        self.records
            .iter()
            .find(|r| {
                matches!(
                    r.action(),
                    StationAction::MediaDac(
                        MediaDacAction::SidetoneToggle | MediaDacAction::SidetonePage
                    )
                )
            })
            .map(|r| r.source_key())
    }
}

/// Summary of the per-device pre-overwrite button backup (no raw serial stored or published).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonBackupInfo {
    pub device_tag: String,
    pub captured_unix_seconds: u64,
    pub record_count: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonBackupFile {
    pub version: u8,
    pub device_fingerprint: String,
    pub captured_unix_seconds: u64,
    pub records: Vec<[u8; GENERAL_KEY_RECORD_LEN]>,
}

impl ButtonBackupFile {
    pub fn info(&self) -> ButtonBackupInfo {
        ButtonBackupInfo {
            device_tag: device_tag(&self.device_fingerprint),
            captured_unix_seconds: self.captured_unix_seconds,
            record_count: self.records.len().min(u8::MAX as usize) as u8,
        }
    }

    pub fn table(&self) -> StationButtonTable {
        StationButtonTable::from_raw_records(self.records.clone())
    }
}

pub fn button_backup_path(backup_dir: &Path, fingerprint: &str) -> PathBuf {
    backup_dir.join(format!("buttons-{fingerprint}.json"))
}

pub fn load_button_backup(
    backup_dir: &Path,
    serial: &str,
) -> Result<Option<ButtonBackupFile>, ButtonProtocolError> {
    let fp =
        device_fingerprint(serial).map_err(|e| ButtonProtocolError::Backup(e.to_string()))?;
    let path = button_backup_path(backup_dir, &fp);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| ButtonProtocolError::Backup(format!("Failed to read button backup: {e}")))?;
    let parsed: ButtonBackupFile = serde_json::from_str(&text)
        .map_err(|e| ButtonProtocolError::Backup(format!("Corrupt button backup JSON: {e}")))?;
    if parsed.device_fingerprint != fp {
        return Err(ButtonProtocolError::BackupDeviceMismatch {
            expected: device_tag(&fp),
            actual: device_tag(&parsed.device_fingerprint),
        });
    }
    parsed.table().validate()?;
    Ok(Some(parsed))
}

/// Capture an atomic per-device pre-overwrite button backup once before the first hardware write.
pub fn ensure_button_backup(
    backup_dir: &Path,
    serial: &str,
    current: &StationButtonTable,
) -> Result<ButtonBackupFile, ButtonProtocolError> {
    if let Some(existing) = load_button_backup(backup_dir, serial)? {
        return Ok(existing);
    }
    current.validate()?;
    let fp =
        device_fingerprint(serial).map_err(|e| ButtonProtocolError::Backup(e.to_string()))?;
    fs::create_dir_all(backup_dir)
        .map_err(|e| ButtonProtocolError::Backup(format!("Failed to create backup directory: {e}")))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let backup = ButtonBackupFile {
        version: 1,
        device_fingerprint: fp.clone(),
        captured_unix_seconds: now,
        records: current.to_raw_records(),
    };
    let json = serde_json::to_string_pretty(&backup)
        .map_err(|e| ButtonProtocolError::Backup(format!("Failed to serialize backup: {e}")))?;
    let path = button_backup_path(backup_dir, &fp);
    let tmp = backup_dir.join(format!("buttons-{fp}.tmp"));
    fs::write(&tmp, json)
        .map_err(|e| ButtonProtocolError::Backup(format!("Failed to write temp backup: {e}")))?;
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    fs::rename(&tmp, &path)
        .map_err(|e| ButtonProtocolError::Backup(format!("Failed to finalize backup: {e}")))?;
    Ok(backup)
}

/// Runtime capability state for hardware button assignment read/write/restore operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardwareRemapStatus {
    Supported,
    UnsupportedFirmware {
        mcu_fw: u16,
        minimum_mcu_fw: u16,
    },
    StationDisconnected,
}

impl HardwareRemapStatus {
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Supported)
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Supported => {
                "Verified 0x20/0x21 hardware button protocol active (full-table read-modify-write)."
                    .to_owned()
            }
            Self::UnsupportedFirmware {
                mcu_fw,
                minimum_mcu_fw,
            } => format!(
                "Base station firmware {mcu_fw} is below the minimum verified version ({minimum_mcu_fw})."
            ),
            Self::StationDisconnected => {
                "Connect the Cloud Alpha 2 Wireless base station to inspect or edit onboard keys."
                    .to_owned()
            }
        }
    }
}

pub fn hardware_remap_status(mcu_fw: Option<u16>) -> HardwareRemapStatus {
    match mcu_fw {
        None => HardwareRemapStatus::StationDisconnected,
        Some(fw) if fw < MIN_HW_EQ_MCU_FW => HardwareRemapStatus::UnsupportedFirmware {
            mcu_fw: fw,
            minimum_mcu_fw: MIN_HW_EQ_MCU_FW,
        },
        Some(_) => HardwareRemapStatus::Supported,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ButtonProtocolError {
    InvalidKeyNumber(u8),
    UnsupportedFirmware { mcu_fw: u16, minimum_mcu_fw: u16 },
    StationUnavailable,
    DuplicateSourceGesture { key: u8, trigger: u8 },
    InvalidTable(String),
    Backup(String),
    BackupDeviceMismatch { expected: String, actual: String },
    MissingBackup,
    Protocol(ProtocolError),
    Hid(String),
    Disconnected,
    ReadbackMismatch { expected_len: usize, actual_len: usize },
}

impl fmt::Display for ButtonProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKeyNumber(key) => {
                write!(f, "Invalid station key number: {key} (expected 1..=6)")
            }
            Self::UnsupportedFirmware {
                mcu_fw,
                minimum_mcu_fw,
            } => write!(
                f,
                "Base station firmware {mcu_fw} is unsupported for button remapping (minimum {minimum_mcu_fw})"
            ),
            Self::StationUnavailable => {
                write!(f, "Base station firmware not confirmed; connect the station first")
            }
            Self::DuplicateSourceGesture { key, trigger } => write!(
                f,
                "Duplicate assignment for Key {key} gesture 0x{trigger:02X}"
            ),
            Self::InvalidTable(msg) => write!(f, "Invalid station button table: {msg}"),
            Self::Backup(msg) => write!(f, "Button backup failed: {msg}"),
            Self::BackupDeviceMismatch { expected, actual } => write!(
                f,
                "Button backup belongs to a different base station (expected {expected}, found {actual})"
            ),
            Self::MissingBackup => {
                write!(f, "No original button backup exists for this base station yet")
            }
            Self::Protocol(e) => write!(f, "{e}"),
            Self::Hid(e) => write!(f, "{e}"),
            Self::Disconnected => write!(f, "The base station disconnected"),
            Self::ReadbackMismatch {
                expected_len,
                actual_len,
            } => write!(
                f,
                "Base station button readback did not match written bindings (expected {expected_len}, read {actual_len})"
            ),
        }
    }
}

impl std::error::Error for ButtonProtocolError {}

impl From<ProtocolError> for ButtonProtocolError {
    fn from(e: ProtocolError) -> Self {
        Self::Protocol(e)
    }
}

impl From<HidError> for ButtonProtocolError {
    fn from(e: HidError) -> Self {
        match e {
            HidError::Disconnected => Self::Disconnected,
            other => Self::Hid(other.to_string()),
        }
    }
}

fn check_firmware(mcu_fw: Option<u16>) -> Result<(), ButtonProtocolError> {
    match hardware_remap_status(mcu_fw) {
        HardwareRemapStatus::Supported => Ok(()),
        HardwareRemapStatus::StationDisconnected => Err(ButtonProtocolError::StationUnavailable),
        HardwareRemapStatus::UnsupportedFirmware {
            mcu_fw,
            minimum_mcu_fw,
        } => Err(ButtonProtocolError::UnsupportedFirmware {
            mcu_fw,
            minimum_mcu_fw,
        }),
    }
}

/// Read all general-key assignment pages (`20 03` -> `21 03`, then `20 04` -> `21 04` per page).
pub fn read_station_assignments<T: HidTransport>(
    dev: &mut T,
    mcu_fw: Option<u16>,
) -> Result<StationButtonTable, ButtonProtocolError> {
    check_firmware(mcu_fw)?;
    let req_pages =
        build_get_general_key_pages(GENERAL_KEY_PROFILE_DEFAULT, GENERAL_KEY_LAYER_BASE);
    let reply_pages = dev.transact(
        &req_pages,
        RESP_GENERAL_KEY,
        SUB_GENERAL_KEY_GET_PAGES,
        1500,
    )?;
    let pages_info = parse_general_key_pages(&reply_pages)?;
    let total_assignments = pages_info.total_assignments as usize;
    let total_pages = pages_info.effective_pages() as usize;
    if total_assignments == 0 || total_pages == 0 {
        return Err(ButtonProtocolError::InvalidTable(
            "Base station reported 0 general-key assignments".to_owned(),
        ));
    }

    let mut raw_records = Vec::with_capacity(total_assignments);
    for page in 0..total_pages {
        let remaining = total_assignments.saturating_sub(raw_records.len());
        if remaining == 0 {
            break;
        }
        let expected_on_page = remaining.min(GENERAL_KEY_DEFS_PER_PAGE);
        let req_page = build_get_general_key_page(GENERAL_KEY_PROFILE_DEFAULT, page as u8);
        let reply_page = dev.transact(
            &req_page,
            RESP_GENERAL_KEY,
            SUB_GENERAL_KEY_GET_DATA,
            1500,
        )?;
        let parsed = parse_general_key_page(&reply_page, page as u8, expected_on_page)?;
        raw_records.extend(parsed);
    }

    let table = StationButtonTable::from_raw_records(raw_records);
    table.validate()?;
    Ok(table)
}

/// Safely write the complete station button table using verified read-modify-write, atomic
/// per-device backup before first overwrite, per-page `21 02` acknowledgement, and full readback.
pub fn write_station_assignments<T: HidTransport>(
    dev: &mut T,
    mcu_fw: Option<u16>,
    backup_dir: &Path,
    serial: &str,
    desired: &StationButtonTable,
) -> Result<(StationButtonTable, ButtonBackupInfo), ButtonProtocolError> {
    check_firmware(mcu_fw)?;
    desired.validate()?;

    let current = read_station_assignments(dev, mcu_fw)?;
    let backup = ensure_button_backup(backup_dir, serial, &current)?;
    if current == *desired {
        return Ok((current, backup.info()));
    }

    let raw = desired.to_raw_records();
    let setup = build_set_general_key_setup(
        GENERAL_KEY_PROFILE_DEFAULT as u16,
        GENERAL_KEY_LAYER_BASE,
        raw.len(),
    )?;
    dev.write_and_wait_ack(&setup, 1500)?;

    for (page_idx, chunk) in raw.chunks(GENERAL_KEY_DEFS_PER_PAGE).enumerate() {
        let page_pkt = build_set_general_key_page(page_idx as u8, chunk);
        let ack = dev.transact(&page_pkt, RESP_GENERAL_KEY, SUB_GENERAL_KEY_DATA, 1500)?;
        parse_set_general_key_page_ack(&ack, page_idx as u8)?;
    }

    let confirmed = read_station_assignments(dev, mcu_fw)?;
    if confirmed != *desired {
        return Err(ButtonProtocolError::ReadbackMismatch {
            expected_len: desired.records.len(),
            actual_len: confirmed.records.len(),
        });
    }
    Ok((confirmed, backup.info()))
}

/// Restore a single physical station key (`1..=6`) from the device backup (or factory defaults)
/// without disturbing the other 5 keys, EQ profiles, lighting, or pairing.
pub fn restore_station_key<T: HidTransport>(
    dev: &mut T,
    mcu_fw: Option<u16>,
    backup_dir: &Path,
    serial: &str,
    key_number: u8,
    to_factory: bool,
) -> Result<(StationButtonTable, ButtonBackupInfo), ButtonProtocolError> {
    if station_key_info(key_number).is_none() {
        return Err(ButtonProtocolError::InvalidKeyNumber(key_number));
    }
    check_firmware(mcu_fw)?;
    let source = if to_factory {
        StationButtonTable::factory_default()
    } else {
        load_button_backup(backup_dir, serial)?
            .ok_or(ButtonProtocolError::MissingBackup)?
            .table()
    };
    let mut next = read_station_assignments(dev, mcu_fw)?;
    next.restore_key_from(key_number, &source)?;
    write_station_assignments(dev, mcu_fw, backup_dir, serial, &next)
}

/// Restore all six station keys from the device backup (or factory defaults) via full-table write
/// + readback verification (never sends a destructive global MCU reset).
pub fn restore_all_station_keys<T: HidTransport>(
    dev: &mut T,
    mcu_fw: Option<u16>,
    backup_dir: &Path,
    serial: &str,
    to_factory: bool,
) -> Result<(StationButtonTable, ButtonBackupInfo), ButtonProtocolError> {
    check_firmware(mcu_fw)?;
    let target = if to_factory {
        StationButtonTable::factory_default()
    } else {
        load_button_backup(backup_dir, serial)?
            .ok_or(ButtonProtocolError::MissingBackup)?
            .table()
    };
    write_station_assignments(dev, mcu_fw, backup_dir, serial, &target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        BatteryInfo, CMD_GENERAL_KEY, REPORT_LEN, SUB_GENERAL_KEY_SETUP,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_backup_dir(tag: &str) -> PathBuf {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hyperx-eq-hx05-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct FakeStationHid {
        table: Vec<[u8; 4]>,
        pending_setup_len: Option<usize>,
        staging: Vec<[u8; 4]>,
        writes: Vec<[u8; REPORT_LEN]>,
        fail_page_read: Option<u8>,
        fail_page_write: Option<u8>,
        corrupt_readback: bool,
    }

    impl FakeStationHid {
        fn factory() -> Self {
            Self {
                table: FACTORY_STATION_RECORDS.to_vec(),
                pending_setup_len: None,
                staging: Vec::new(),
                writes: Vec::new(),
                fail_page_read: None,
                fail_page_write: None,
                corrupt_readback: false,
            }
        }
    }

    impl HidTransport for FakeStationHid {
        fn transact(
            &mut self,
            request: &[u8; REPORT_LEN],
            expected_report: u8,
            expected_sub: u8,
            _timeout_ms: u32,
        ) -> Result<[u8; REPORT_LEN], HidError> {
            self.writes.push(*request);
            match (request[0], request[1]) {
                (CMD_GENERAL_KEY, SUB_GENERAL_KEY_GET_PAGES) => {
                    assert_eq!((expected_report, expected_sub), (0x21, 0x03));
                    let mut rep = [0u8; REPORT_LEN];
                    rep[0] = RESP_GENERAL_KEY;
                    rep[1] = SUB_GENERAL_KEY_GET_PAGES;
                    rep[2] = 0x00; // Matches real Cloud Alpha 2 Wireless MCU behavior
                    rep[3] = self.table.len() as u8;
                    Ok(rep)
                }
                (CMD_GENERAL_KEY, SUB_GENERAL_KEY_GET_DATA) => {
                    assert_eq!((expected_report, expected_sub), (0x21, 0x04));
                    let pg = request[3];
                    if self.fail_page_read == Some(pg) {
                        return Err(HidError::Timeout { op: "read page" });
                    }
                    let mut rep = [0u8; REPORT_LEN];
                    rep[0] = RESP_GENERAL_KEY;
                    rep[1] = SUB_GENERAL_KEY_GET_DATA;
                    rep[2] = pg;
                    rep[3] = 0x00;
                    let start = pg as usize * GENERAL_KEY_DEFS_PER_PAGE;
                    for (i, rec) in self
                        .table
                        .iter()
                        .skip(start)
                        .take(GENERAL_KEY_DEFS_PER_PAGE)
                        .enumerate()
                    {
                        let mut bytes = *rec;
                        if self.corrupt_readback && pg == 0 && i == 0 {
                            bytes[2] ^= 0xFF;
                        }
                        let off = 4 + i * 4;
                        rep[off..off + 4].copy_from_slice(&bytes);
                    }
                    Ok(rep)
                }
                (CMD_GENERAL_KEY, SUB_GENERAL_KEY_DATA) => {
                    assert_eq!((expected_report, expected_sub), (0x21, 0x02));
                    let pg = request[2];
                    if self.fail_page_write == Some(pg) {
                        let mut rep = [0u8; REPORT_LEN];
                        rep[0] = RESP_GENERAL_KEY;
                        rep[1] = SUB_GENERAL_KEY_DATA;
                        rep[2] = pg;
                        rep[3] = 0x01; // non-zero status error
                        return Ok(rep);
                    }
                    let total = self.pending_setup_len.unwrap_or(0);
                    let start = pg as usize * GENERAL_KEY_DEFS_PER_PAGE;
                    let count = total.saturating_sub(start).min(GENERAL_KEY_DEFS_PER_PAGE);
                    for i in 0..count {
                        let off = 4 + i * 4;
                        self.staging.push([
                            request[off],
                            request[off + 1],
                            request[off + 2],
                            request[off + 3],
                        ]);
                    }
                    if self.staging.len() >= total {
                        self.table = std::mem::take(&mut self.staging);
                        self.pending_setup_len = None;
                    }
                    let mut rep = [0u8; REPORT_LEN];
                    rep[0] = RESP_GENERAL_KEY;
                    rep[1] = SUB_GENERAL_KEY_DATA;
                    rep[2] = pg;
                    rep[3] = 0x00;
                    Ok(rep)
                }
                _ => Err(HidError::NoMatchingReply { op: "unexpected" }),
            }
        }

        fn write_and_wait_ack(
            &mut self,
            request: &[u8; REPORT_LEN],
            _timeout_ms: u32,
        ) -> Result<(), HidError> {
            self.writes.push(*request);
            if request[0] == CMD_GENERAL_KEY && request[1] == SUB_GENERAL_KEY_SETUP {
                self.pending_setup_len = Some(request[6] as usize);
                self.staging.clear();
                return Ok(());
            }
            Err(HidError::NoMatchingReply { op: "unexpected" })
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

    #[test]
    fn station_keys_cover_all_six_physical_positions_and_factory_defaults() {
        let factory = StationButtonTable::factory_default();
        assert_eq!(factory.records.len(), 18);
        factory.validate().unwrap();
        for (idx, info) in STATION_KEYS.iter().enumerate() {
            assert_eq!(info.index, idx);
            assert_eq!(info.number, idx as u8 + 1);
            assert_eq!(station_key_info(info.number), Some(info));
        }
        assert!(station_key_info(0).is_none());
        assert!(station_key_info(7).is_none());
        assert_eq!(
            factory.get(2, StationGesture::Hold).unwrap().action(),
            StationAction::MediaDac(MediaDacAction::ChatMixCenter)
        );
        assert_eq!(
            factory.get(3, StationGesture::Hold).unwrap().action(),
            StationAction::MediaDac(MediaDacAction::SidetoneToggle)
        );
        assert_eq!(
            factory.get(4, StationGesture::Tap).unwrap().action(),
            StationAction::MediaDac(MediaDacAction::PlaybackMute)
        );
        assert_eq!(
            factory.get(6, StationGesture::DoubleTap).unwrap().action(),
            StationAction::Consumer(ConsumerAction::NextTrack)
        );
        assert_eq!(
            factory.get(6, StationGesture::Hold).unwrap().action(),
            StationAction::Consumer(ConsumerAction::PrevTrack)
        );
    }

    #[test]
    fn single_key_edit_preserves_unknown_actions_other_gestures_and_supports_restore_one_and_all() {
        let dir = temp_backup_dir("rw-restore");
        let mut dev = FakeStationHid::factory();
        // Inject an unrecognized custom action on K5 Double and an extra gesture 0x02 (triple tap) on K1.
        dev.table[13] = [0x09, 0x05, 0xAB, TRIGGER_DOUBLE];
        dev.table.push([0x06, 0x01, 0x77, 0x02]);
        let original = read_station_assignments(&mut dev, Some(24873)).unwrap();
        assert_eq!(original.records.len(), 19);

        // Edit ONLY K4 Tap -> Mic Mute and K6 Tap -> Keyboard F13; all other entries survive untouched.
        let mut edited = original.clone();
        edited
            .set(4, StationGesture::Tap, StationAction::MediaDac(MediaDacAction::MicMute))
            .unwrap();
        edited
            .set(6, StationGesture::Tap, StationAction::Keyboard(HidKeyboardKey(0x68)))
            .unwrap();
        let (confirmed, backup_info) =
            write_station_assignments(&mut dev, Some(24873), &dir, "SERIAL_A", &edited).unwrap();
        assert_eq!(confirmed, edited);
        assert_eq!(backup_info.record_count, 19);
        assert_eq!(confirmed.suggested_mic_mute_key(), Some(4));
        assert_eq!(confirmed.suggested_sidetone_key(), Some(3));
        // Unknown action & extra gesture preserved byte-for-byte!
        assert_eq!(confirmed.records[13].raw, [0x09, 0x05, 0xAB, TRIGGER_DOUBLE]);
        assert_eq!(confirmed.records[18].raw, [0x06, 0x01, 0x77, 0x02]);
        // K2 Hold, K3 Hold, K6 Double & K6 Hold preserved!
        assert_eq!(
            confirmed.get(2, StationGesture::Hold).unwrap().action(),
            StationAction::MediaDac(MediaDacAction::ChatMixCenter)
        );
        assert_eq!(
            confirmed.get(6, StationGesture::DoubleTap).unwrap().action(),
            StationAction::Consumer(ConsumerAction::NextTrack)
        );

        // Identical write skips hardware write packets (read-only check only).
        let writes_before = dev.writes.len();
        let (same, _) =
            write_station_assignments(&mut dev, Some(24873), &dir, "SERIAL_A", &edited).unwrap();
        assert_eq!(same, edited);
        assert!(
            !dev.writes[writes_before..]
                .iter()
                .any(|p| p[0] == CMD_GENERAL_KEY && p[1] == SUB_GENERAL_KEY_SETUP)
        );

        // Restore ONLY Key 4 from backup -> K4 returns to PlaybackMute while K6 stays F13!
        let (after_one, _) =
            restore_station_key(&mut dev, Some(24873), &dir, "SERIAL_A", 4, false).unwrap();
        assert_eq!(
            after_one.get(4, StationGesture::Tap).unwrap().action(),
            StationAction::MediaDac(MediaDacAction::PlaybackMute)
        );
        assert_eq!(
            after_one.get(6, StationGesture::Tap).unwrap().action(),
            StationAction::Keyboard(HidKeyboardKey(0x68))
        );

        // Restore ALL 6 from backup -> exact original 19 records restored, never calling 0x20 0x05!
        let (after_all, _) =
            restore_all_station_keys(&mut dev, Some(24873), &dir, "SERIAL_A", false).unwrap();
        assert_eq!(after_all, original);
        assert!(
            !dev.writes
                .iter()
                .any(|p| p[0] == CMD_GENERAL_KEY && p[1] == 0x05),
            "must never send destructive global MCU reset 0x20 0x05"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_source_old_firmware_partial_reads_failed_writes_and_cross_device_backup_fail_safely() {
        let dir = temp_backup_dir("guards");
        let mut dev = FakeStationHid::factory();

        // Unsupported firmware sends ZERO HID packets.
        assert!(matches!(
            read_station_assignments(&mut dev, Some(24000)),
            Err(ButtonProtocolError::UnsupportedFirmware {
                mcu_fw: 24000,
                minimum_mcu_fw: MIN_HW_EQ_MCU_FW,
            })
        ));
        assert!(dev.writes.is_empty());

        // Duplicate (key, trigger) is rejected before touching transport.
        let mut dup = StationButtonTable::factory_default();
        dup.records.push(dup.records[0]);
        assert!(matches!(
            write_station_assignments(&mut dev, Some(24873), &dir, "SERIAL_B", &dup),
            Err(ButtonProtocolError::DuplicateSourceGesture { key: 1, trigger: 0 })
        ));
        assert!(dev.writes.is_empty());

        // Partial page read failure aborts cleanly.
        dev.fail_page_read = Some(1);
        assert!(read_station_assignments(&mut dev, Some(24873)).is_err());
        dev.fail_page_read = None;

        // Failed page write status aborts cleanly.
        let mut mod_tbl = StationButtonTable::factory_default();
        mod_tbl
            .set(4, StationGesture::Tap, StationAction::MediaDac(MediaDacAction::MicMute))
            .unwrap();
        dev.fail_page_write = Some(1);
        assert!(matches!(
            write_station_assignments(&mut dev, Some(24873), &dir, "SERIAL_B", &mod_tbl),
            Err(ButtonProtocolError::Protocol(
                ProtocolError::GeneralKeyStatusError { sub_id: 0x02, status: 0x01 }
            ))
        ));
        dev.fail_page_write = None;

        // Readback mismatch is detected and reported.
        dev.corrupt_readback = true;
        assert!(matches!(
            write_station_assignments(&mut dev, Some(24873), &dir, "SERIAL_B", &mod_tbl),
            Err(ButtonProtocolError::ReadbackMismatch { .. })
        ));
        dev.corrupt_readback = false;

        // Cross-device backup tampering is rejected cleanly.
        let fp_c = device_fingerprint("SERIAL_C").unwrap();
        let bad_backup = ButtonBackupFile {
            version: 1,
            device_fingerprint: device_fingerprint("OTHER_DEVICE").unwrap(),
            captured_unix_seconds: 1_700_000_000,
            records: FACTORY_STATION_RECORDS.to_vec(),
        };
        fs::write(
            button_backup_path(&dir, &fp_c),
            serde_json::to_string(&bad_backup).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            load_button_backup(&dir, "SERIAL_C"),
            Err(ButtonProtocolError::BackupDeviceMismatch { .. })
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}

//! Cloud Alpha 2 Wireless base station button layout and hardware-remapping capability gate.
//!
//! Hardware button remapping over USB HID (`VID_03F0&PID_08BE`, UsagePage `0xFF13`, Usage `0xFF00`)
//! is intentionally blocked until the device's general-key report family is captured and verified.
//! No speculative reads, writes, or resets are issued.

use crate::hid::HidTransport;
use crate::protocol::{MIN_HW_EQ_MCU_FW, STATION_BUTTON_COUNT};
use std::fmt;

/// Physical separation notice between the 6 base station keys and the headset mic control.
pub const CENTER_MIC_CONTROL_NOTE: &str =
    "The headset mic mute/monitoring control is separate from the 6 base station keys (K1–K6).";

/// Exact missing protocol evidence required before enabling hardware station-key remapping.
pub const MISSING_PROTOCOL_EVIDENCE: &[&str] = &[
    "Verified general-key HID report IDs, sub-IDs, page count, and page-read packet layouts on 03F0:08BE (FF13:FF00).",
    "Confirmed source-key ID mapping for physical positions K1–K6 (never inferred from Profile 2 LED indices).",
    "Confirmed trigger/gesture encoding (tap, double-tap, triple-tap, hold) and lossless preservation of unknown actions.",
    "Confirmed destination action encoding (native controls, keyboard/media keys, macros), commit reply, read-after-write verification, and target profile persistence.",
    "Confirmed single-key and all-six restore commands that preserve onboard EQ slots, pairing, lighting, and firmware.",
    "Confirmed distinguishable vendor button-event source for host-side app actions without conflicting native execution.",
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
            Self::OnboardHardware => "Onboard · works with app closed",
            Self::RequiresAppTray => "Requires HyperX EQ tray",
        }
    }
}

/// Static description of one physical Cloud Alpha 2 Wireless base station button (`K1`–`K6`).
///
/// Order follows the documented MediaDAC layout: top row left-to-right (`K1`–`K3`),
/// then bottom row left-to-right (`K4`–`K6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StationKeyInfo {
    /// Zero-based display/key slot (`0..6`).
    pub index: usize,
    /// One-based physical key number (`1..=6`, matching HX-04 remap-safe indicator key numbers).
    pub number: u8,
    /// Human-readable physical location on the base station keypad.
    pub position: &'static str,
    /// Short factory label shown on the station graphic.
    pub factory_short_label: &'static str,
    /// Documented factory tap behavior.
    pub factory_tap: &'static str,
    /// Documented factory hold behavior, when present.
    pub factory_hold: Option<&'static str>,
}

/// Documented physical positions and factory defaults for the 6 base station keys.
pub const STATION_KEYS: [StationKeyInfo; STATION_BUTTON_COUNT] = [
    StationKeyInfo {
        index: 0,
        number: 1,
        position: "Top left",
        factory_short_label: "Mic gain",
        factory_tap: "Adjust microphone gain",
        factory_hold: None,
    },
    StationKeyInfo {
        index: 1,
        number: 2,
        position: "Top center",
        factory_short_label: "Game/Chat",
        factory_tap: "Adjust Game/Chat balance",
        factory_hold: Some("Center Game/Chat balance (128)"),
    },
    StationKeyInfo {
        index: 2,
        number: 3,
        position: "Top right",
        factory_short_label: "Sidetone",
        factory_tap: "Adjust sidetone level",
        factory_hold: Some("Toggle microphone monitoring"),
    },
    StationKeyInfo {
        index: 3,
        number: 4,
        position: "Bottom left",
        factory_short_label: "Mute",
        factory_tap: "Toggle mute",
        factory_hold: None,
    },
    StationKeyInfo {
        index: 4,
        number: 5,
        position: "Bottom center",
        factory_short_label: "EQ",
        factory_tap: "Cycle onboard EQ profile",
        factory_hold: None,
    },
    StationKeyInfo {
        index: 5,
        number: 6,
        position: "Bottom right",
        factory_short_label: "Play",
        factory_tap: "Play / Pause media",
        factory_hold: None,
    },
];

pub fn station_key_info(number: u8) -> Option<&'static StationKeyInfo> {
    if !(1..=STATION_BUTTON_COUNT as u8).contains(&number) {
        return None;
    }
    Some(&STATION_KEYS[number as usize - 1])
}

/// Runtime capability state for hardware button assignment read/write/restore operations.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum HardwareRemapStatus {
    /// Connected station MCU firmware is below the verified baseline.
    UnsupportedFirmware {
        mcu_fw: u16,
        minimum_mcu_fw: u16,
    },
    /// General-key HID protocol is not yet verified from captures or public specs.
    Blocked {
        reason: &'static str,
        missing_evidence: &'static [&'static str],
    },
}

impl HardwareRemapStatus {
    pub fn summary(&self) -> String {
        match self {
            Self::UnsupportedFirmware {
                mcu_fw,
                minimum_mcu_fw,
            } => format!(
                "Base station firmware {mcu_fw} is below the minimum supported version ({minimum_mcu_fw})."
            ),
            Self::Blocked { reason, .. } => (*reason).to_owned(),
        }
    }
}

/// Evaluate whether hardware station button remapping can run for the reported base station MCU.
///
/// Always refuses writes when firmware is below the verified baseline or while the general-key
/// HID protocol remains unverified.
pub fn hardware_remap_status(mcu_fw: Option<u16>) -> HardwareRemapStatus {
    if let Some(fw) = mcu_fw
        && fw < MIN_HW_EQ_MCU_FW
    {
        return HardwareRemapStatus::UnsupportedFirmware {
            mcu_fw: fw,
            minimum_mcu_fw: MIN_HW_EQ_MCU_FW,
        };
    }
    HardwareRemapStatus::Blocked {
        reason: "Hardware button remapping is disabled until the base station general-key HID protocol is captured and verified.",
        missing_evidence: MISSING_PROTOCOL_EVIDENCE,
    }
}

// Guarded HID entry points stay uncalled by the UI while the general-key protocol is blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ButtonProtocolError {
    InvalidKeyNumber(u8),
    UnsupportedFirmware { mcu_fw: u16, minimum_mcu_fw: u16 },
    UnverifiedProtocol {
        operation: &'static str,
        reason: &'static str,
    },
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
                "Base station firmware {mcu_fw} is unsupported for button operations (minimum {minimum_mcu_fw})"
            ),
            Self::UnverifiedProtocol { operation, reason } => {
                write!(f, "{operation} blocked: {reason}")
            }
        }
    }
}

impl std::error::Error for ButtonProtocolError {}

#[allow(dead_code)]
fn check_gate(operation: &'static str, mcu_fw: Option<u16>) -> Result<(), ButtonProtocolError> {
    match hardware_remap_status(mcu_fw) {
        HardwareRemapStatus::UnsupportedFirmware {
            mcu_fw,
            minimum_mcu_fw,
        } => Err(ButtonProtocolError::UnsupportedFirmware {
            mcu_fw,
            minimum_mcu_fw,
        }),
        HardwareRemapStatus::Blocked { reason, .. } => {
            Err(ButtonProtocolError::UnverifiedProtocol { operation, reason })
        }
    }
}

/// Guarded hardware assignment read: refuses to issue speculative HID packets while protocol is unverified.
#[allow(dead_code)]
pub fn read_station_assignments<T: HidTransport>(
    _dev: &mut T,
    mcu_fw: Option<u16>,
) -> Result<(), ButtonProtocolError> {
    check_gate("Station button read", mcu_fw)
}

/// Guarded single-key hardware assignment write: refuses to issue speculative HID packets.
#[allow(dead_code)]
pub fn write_station_assignment<T: HidTransport>(
    _dev: &mut T,
    mcu_fw: Option<u16>,
    key_number: u8,
) -> Result<(), ButtonProtocolError> {
    if station_key_info(key_number).is_none() {
        return Err(ButtonProtocolError::InvalidKeyNumber(key_number));
    }
    check_gate("Station button write", mcu_fw)
}

/// Guarded single-key restore: refuses to issue speculative HID packets or global resets.
#[allow(dead_code)]
pub fn restore_station_key<T: HidTransport>(
    _dev: &mut T,
    mcu_fw: Option<u16>,
    key_number: u8,
) -> Result<(), ButtonProtocolError> {
    if station_key_info(key_number).is_none() {
        return Err(ButtonProtocolError::InvalidKeyNumber(key_number));
    }
    check_gate("Single-key restore", mcu_fw)
}

/// Guarded restore-all: refuses to issue speculative HID packets or destructive global resets.
#[allow(dead_code)]
pub fn restore_all_station_keys<T: HidTransport>(
    _dev: &mut T,
    mcu_fw: Option<u16>,
) -> Result<(), ButtonProtocolError> {
    check_gate("Restore all station keys", mcu_fw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::HidError;
    use crate::protocol::{BatteryInfo, REPORT_LEN};

    #[derive(Default)]
    struct ZeroTrafficTransport {
        writes: usize,
        reads: usize,
    }

    impl HidTransport for ZeroTrafficTransport {
        fn transact(
            &mut self,
            _request: &[u8; REPORT_LEN],
            _expected_report: u8,
            _expected_sub: u8,
            _timeout_ms: u32,
        ) -> Result<[u8; REPORT_LEN], HidError> {
            self.reads += 1;
            self.writes += 1;
            Err(HidError::Timeout { op: "transact" })
        }

        fn write_and_wait_ack(
            &mut self,
            _request: &[u8; REPORT_LEN],
            _timeout_ms: u32,
        ) -> Result<(), HidError> {
            self.writes += 1;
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

    #[test]
    fn station_keys_cover_all_six_physical_positions_in_order() {
        assert_eq!(STATION_KEYS.len(), STATION_BUTTON_COUNT);
        for (idx, info) in STATION_KEYS.iter().enumerate() {
            assert_eq!(info.index, idx);
            assert_eq!(info.number, idx as u8 + 1);
            assert_eq!(station_key_info(info.number), Some(info));
        }
        assert!(station_key_info(0).is_none());
        assert!(station_key_info(7).is_none());
        // Verify documented hold defaults are preserved on K2 (center mix) and K3 (monitoring).
        assert!(STATION_KEYS[1].factory_hold.is_some());
        assert!(STATION_KEYS[2].factory_hold.is_some());
    }

    #[test]
    fn unverified_protocol_and_unsupported_firmware_never_send_hid_packets() {
        let mut dev = ZeroTrafficTransport::default();

        // Valid firmware still blocks while general-key HID protocol is unverified.
        assert!(matches!(
            read_station_assignments(&mut dev, Some(24873)),
            Err(ButtonProtocolError::UnverifiedProtocol { .. })
        ));
        assert!(matches!(
            write_station_assignment(&mut dev, Some(24873), 1),
            Err(ButtonProtocolError::UnverifiedProtocol { .. })
        ));
        assert!(matches!(
            restore_station_key(&mut dev, Some(24873), 6),
            Err(ButtonProtocolError::UnverifiedProtocol { .. })
        ));
        assert!(matches!(
            restore_all_station_keys(&mut dev, Some(24873)),
            Err(ButtonProtocolError::UnverifiedProtocol { .. })
        ));

        // Unsupported firmware is rejected explicitly before any transport call.
        assert!(matches!(
            read_station_assignments(&mut dev, Some(24000)),
            Err(ButtonProtocolError::UnsupportedFirmware {
                mcu_fw: 24000,
                minimum_mcu_fw: MIN_HW_EQ_MCU_FW,
            })
        ));
        assert!(matches!(
            write_station_assignment(&mut dev, Some(24000), 2),
            Err(ButtonProtocolError::UnsupportedFirmware { .. })
        ));

        // Out-of-range key indices are rejected explicitly.
        assert_eq!(
            write_station_assignment(&mut dev, Some(24873), 0),
            Err(ButtonProtocolError::InvalidKeyNumber(0))
        );
        assert_eq!(
            restore_station_key(&mut dev, Some(24873), 7),
            Err(ButtonProtocolError::InvalidKeyNumber(7))
        );

        // Zero speculative HID reads or writes occurred.
        assert_eq!(dev.writes, 0);
        assert_eq!(dev.reads, 0);
    }
}

//! Multi-slot onboard hardware EQ profile management:
//! - SHA-256 device fingerprinting (never exposes raw serial numbers in backups or logs)
//! - Recoverable per-device pre-overwrite backups with cross-device protection
//! - Slot validation, follow/lock physical station tracking, deferred sleeping edits, and safe bypass

use crate::config::Config;
use crate::engine::{
    EngineError, HeadsetSnapshot, query_battery, query_led_brightness, query_live_audio,
    query_prompt_sound, query_rf_connected, query_validated_onboard_eq, read_live_audio,
    select_onboard_slot_with_delay, set_prompt_sound, validate_onboard_capabilities,
    write_onboard_slot_bands_with_delay,
};
use crate::hid::{HidError, HidTransport};
use crate::ipc::{
    ActiveProfileCue, HardwareSlotState, OnboardBackupInfo, OnboardProfilesState, SlotSyncStatus,
};
use crate::protocol::{
    DeviceInfo, GenericAudioSettings, MAX_GAIN_DB, MIN_GAIN_DB, MIN_HW_EQ_MCU_FW,
    ONBOARD_EQ_SLOT_COUNT, OnboardEqSlot, gains_to_wire_bands,
};
use crate::log_info;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Quiet time before an EQ change is written to the headset's flash: scroll and keyboard curve
/// edits in the window, EQ on/off toggles in the daemon.
pub const WRITE_SETTLE: Duration = Duration::from_millis(750);

const BACKUP_SCHEMA_VERSION: u32 = 1;
const DEVICE_FINGERPRINT_PREFIX: &str = "hyperx-alpha2-wireless:";

/// Minimal FIPS 180-4 SHA-256 implementation so per-device backups never store or log raw serials
/// without adding external dependencies.
pub fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Deterministic non-reversible fingerprint of a headset serial number.
/// Rejects blank serials so per-device backups cannot collide across unidentified units.
pub fn device_fingerprint(serial: &str) -> Result<String, EngineError> {
    let trimmed = serial.trim();
    if trimmed.is_empty() {
        return Err(EngineError::BackupFailed(
            "Headset did not report a device identifier for per-device backup".to_owned(),
        ));
    }
    let mut material = String::with_capacity(DEVICE_FINGERPRINT_PREFIX.len() + trimmed.len());
    material.push_str(DEVICE_FINGERPRINT_PREFIX);
    material.push_str(trimmed);
    Ok(sha256_hex(material.as_bytes()))
}

pub fn device_tag(fingerprint: &str) -> String {
    fingerprint.chars().take(12).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackedUpSlot {
    pub index: u8,
    pub gains_db: [f32; 10],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnboardEqBackup {
    pub schema_version: u32,
    /// Full SHA-256 fingerprint of the headset serial (never the raw serial number).
    pub device_fingerprint: String,
    pub captured_unix_seconds: u64,
    pub mcu_fw: u16,
    pub headset_fw: u16,
    pub active_slot: u8,
    pub slot_count: u8,
    pub slots: Vec<BackedUpSlot>,
}

impl OnboardEqBackup {
    pub fn info(&self) -> OnboardBackupInfo {
        OnboardBackupInfo {
            device_tag: device_tag(&self.device_fingerprint),
            captured_unix_seconds: self.captured_unix_seconds,
            active_slot: self.active_slot,
            slot_count: self.slot_count,
        }
    }

    pub fn validate_for_device(
        &self,
        expected_fingerprint: &str,
        supported_slots: u8,
    ) -> Result<(), EngineError> {
        if self.schema_version != BACKUP_SCHEMA_VERSION {
            return Err(EngineError::BackupFailed(format!(
                "Unsupported backup schema version {}",
                self.schema_version
            )));
        }
        if self.device_fingerprint != expected_fingerprint {
            return Err(EngineError::BackupDeviceMismatch);
        }
        if self.slot_count == 0
            || self.slot_count > ONBOARD_EQ_SLOT_COUNT as u8
            || self.slot_count > supported_slots
        {
            return Err(EngineError::BackupFailed(format!(
                "Backup slot count {} is not compatible with headset ({supported_slots} slot(s))",
                self.slot_count
            )));
        }
        if !(1..=self.slot_count).contains(&self.active_slot) {
            return Err(EngineError::BackupFailed(format!(
                "Backup active slot {} is out of range 1..={}",
                self.active_slot, self.slot_count
            )));
        }
        if self.slots.len() != self.slot_count as usize {
            return Err(EngineError::BackupFailed(format!(
                "Backup contains {} slot entries (expected {})",
                self.slots.len(),
                self.slot_count
            )));
        }
        let mut seen = [false; ONBOARD_EQ_SLOT_COUNT];
        for slot in &self.slots {
            if !(1..=self.slot_count).contains(&slot.index) {
                return Err(EngineError::BackupFailed(format!(
                    "Backup contains invalid slot index {}",
                    slot.index
                )));
            }
            let idx = slot.index as usize - 1;
            if seen[idx] {
                return Err(EngineError::BackupFailed(format!(
                    "Backup contains duplicate slot {}",
                    slot.index
                )));
            }
            seen[idx] = true;
            for &g in &slot.gains_db {
                if !g.is_finite() || !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&g) {
                    return Err(EngineError::BackupFailed(format!(
                        "Backup slot {} contains out-of-range gain {g}",
                        slot.index
                    )));
                }
            }
        }
        Ok(())
    }
}

pub fn backup_path_for(backup_dir: &Path, fingerprint: &str) -> PathBuf {
    let tag: String = fingerprint.chars().take(16).collect();
    backup_dir.join(format!("onboard-eq-{tag}.toml"))
}

pub fn load_backup_for_fingerprint(
    backup_dir: &Path,
    fingerprint: &str,
    supported_slots: u8,
) -> Result<Option<OnboardEqBackup>, EngineError> {
    let path = backup_path_for(backup_dir, fingerprint);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| EngineError::BackupFailed(format!("Could not read backup: {e}")))?;
    let backup: OnboardEqBackup = toml::from_str(&text)
        .map_err(|e| EngineError::BackupFailed(format!("Could not parse backup: {e}")))?;
    backup.validate_for_device(fingerprint, supported_slots)?;
    Ok(Some(backup))
}

/// Preserve a local per-device backup of all validated onboard slots before the first overwrite.
/// Never overwrites an existing valid backup for the same headset.
pub fn ensure_backup_before_write(
    backup_dir: &Path,
    info: &DeviceInfo,
    active_slot: u8,
    supported_slots: u8,
    validated_slots: &[OnboardEqSlot],
) -> Result<OnboardBackupInfo, EngineError> {
    let fingerprint = device_fingerprint(&info.serial)?;
    if let Some(existing) = load_backup_for_fingerprint(backup_dir, &fingerprint, supported_slots)?
    {
        return Ok(existing.info());
    }
    if supported_slots == 0 || validated_slots.len() != supported_slots as usize {
        return Err(EngineError::BackupFailed(
            "All supported onboard slots must be read and validated before saving a backup"
                .to_owned(),
        ));
    }
    let mut slots = Vec::with_capacity(supported_slots as usize);
    for expected in 1..=supported_slots {
        let Some(slot) = validated_slots.iter().find(|s| s.eq_index == expected) else {
            return Err(EngineError::BackupFailed(format!(
                "Missing validated slot {expected} for backup"
            )));
        };
        slot.validate_playback(expected)?;
        slots.push(BackedUpSlot {
            index: expected,
            gains_db: slot.gains_db(),
        });
    }
    let backup = OnboardEqBackup {
        schema_version: BACKUP_SCHEMA_VERSION,
        device_fingerprint: fingerprint.clone(),
        captured_unix_seconds: unix_now(),
        mcu_fw: info.mcu_fw,
        headset_fw: info.headset_fw,
        active_slot: active_slot.clamp(1, supported_slots),
        slot_count: supported_slots,
        slots,
    };
    backup.validate_for_device(&fingerprint, supported_slots)?;

    fs::create_dir_all(backup_dir)
        .map_err(|e| EngineError::BackupFailed(format!("Could not create backup folder: {e}")))?;
    let path = backup_path_for(backup_dir, &fingerprint);
    let tmp = path.with_extension("toml.tmp");
    let body = toml::to_string_pretty(&backup)
        .map_err(|e| EngineError::BackupFailed(format!("Could not serialize backup: {e}")))?;
    let header = "# HyperX EQ — Original Onboard Hardware EQ Backup\n\
                  # Keyed by non-reversible device fingerprint (no serial number stored).\n\n";
    fs::write(&tmp, format!("{header}{body}"))
        .map_err(|e| EngineError::BackupFailed(format!("Could not write backup: {e}")))?;
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(EngineError::BackupFailed(format!(
            "Could not finalize backup: {e}"
        )));
    }
    // Verify the written backup parses cleanly before allowing any flash write.
    let verified = load_backup_for_fingerprint(backup_dir, &fingerprint, supported_slots)?
        .ok_or_else(|| {
            EngineError::BackupFailed("Backup file disappeared after write".to_owned())
        })?;
    Ok(verified.info())
}

#[derive(Debug, Clone)]
pub struct RestoreOutcome {
    pub backup: OnboardBackupInfo,
    pub audio: GenericAudioSettings,
    pub restored_slots: [Option<OnboardEqSlot>; ONBOARD_EQ_SLOT_COUNT],
    pub slots_written: u8,
    /// The slots that were actually rewritten, in write order.
    pub written_slots: Vec<u8>,
    pub slot_switched: bool,
}

/// Deliberately restore a validated `OnboardEqBackup` to the connected headset.
/// Refuses cross-device restores before issuing any HID write.
pub fn restore_backup_data<T: HidTransport>(
    dev: &mut T,
    backup: &OnboardEqBackup,
    info: &DeviceInfo,
    with_depop: bool,
    poll_delay: Duration,
) -> Result<RestoreOutcome, EngineError> {
    if info.mcu_fw < MIN_HW_EQ_MCU_FW {
        return Err(EngineError::UnsupportedFirmware {
            actual: info.mcu_fw,
            min_required: MIN_HW_EQ_MCU_FW,
        });
    }
    let fingerprint = device_fingerprint(&info.serial)?;
    if backup.device_fingerprint != fingerprint {
        return Err(EngineError::BackupDeviceMismatch);
    }
    if dev.take_rf_disconnect() || !query_rf_connected(dev)? {
        return Err(EngineError::HeadsetUnavailable);
    }
    let audio = query_live_audio(dev)?;
    let supported = validate_onboard_capabilities(&audio)?;
    backup.validate_for_device(&fingerprint, supported)?;

    let mut restored_slots = [None, None, None];
    let mut slots_written = 0u8;
    let mut written_slots = Vec::new();
    for entry in &backup.slots {
        let desired = gains_to_wire_bands(&entry.gains_db);
        let (slot, written) = write_onboard_slot_bands_with_delay(
            dev,
            entry.index,
            &desired,
            with_depop,
            false,
            poll_delay,
        )?;
        restored_slots[entry.index as usize - 1] = Some(slot);
        if written {
            slots_written += 1;
            written_slots.push(entry.index);
        }
    }

    let (confirmed_audio, slot_switched) =
        select_onboard_slot_with_delay(dev, backup.active_slot, poll_delay)?;

    Ok(RestoreOutcome {
        backup: backup.info(),
        audio: confirmed_audio,
        restored_slots,
        slots_written,
        written_slots,
        slot_switched,
    })
}

pub fn restore_device_backup<T: HidTransport>(
    dev: &mut T,
    backup_dir: &Path,
    info: &DeviceInfo,
    with_depop: bool,
    poll_delay: Duration,
) -> Result<RestoreOutcome, EngineError> {
    let fingerprint = device_fingerprint(&info.serial)?;
    let backup = load_backup_for_fingerprint(backup_dir, &fingerprint, ONBOARD_EQ_SLOT_COUNT as u8)?
        .ok_or(EngineError::BackupNotFound)?;
    restore_backup_data(dev, &backup, info, with_depop, poll_delay)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingSlotWrite {
    pub slot: u8,
    pub name: String,
    pub gains_db: [f32; 10],
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct ProfileSyncOutcome {
    pub snapshot: HeadsetSnapshot,
    pub profiles: OnboardProfilesState,
    pub bands_written: u8,
    pub slot_switched: bool,
    pub prompt_updated: bool,
    pub config_changed: bool,
}

/// Stateful multi-slot onboard profile controller shared by the background monitor loop and tests.
///
/// Tracks per-slot hardware reads, pending deferred edits bound to their exact slot, active bypass
/// slot (preventing flat curve leaks), confirmed active profile sequence (for HX-04 ring cues),
/// and pre-overwrite backup state.
pub struct ProfileSyncController {
    poll_delay: Duration,
    device_fingerprint: Option<String>,
    supported_slots: u8,
    confirmed_active_slot: Option<u8>,
    active_cue_seq: u64,
    hardware_slots: [HardwareSlotState; ONBOARD_EQ_SLOT_COUNT],
    validated_slots: [Option<OnboardEqSlot>; ONBOARD_EQ_SLOT_COUNT],
    bypassed_slot: Option<u8>,
    pending_writes: [Option<PendingSlotWrite>; ONBOARD_EQ_SLOT_COUNT],
    backup: Option<OnboardBackupInfo>,
    write_block_reason: Option<String>,
    /// How long an EQ on/off change waits before its slot write (zero writes at once).
    toggle_settle: Duration,
    /// The `enabled` value the last sync saw, to notice EQ on/off toggles.
    seen_enabled: Option<bool>,
    /// EQ on/off writes wait until this moment, so a toggle and its undo write nothing.
    toggle_hold_until: Option<Instant>,
    /// Slot writes the headset confirmed since this controller started.
    flash_writes: u64,
}

impl Default for ProfileSyncController {
    fn default() -> Self {
        Self::new()
    }
}

impl ProfileSyncController {
    pub fn new() -> Self {
        Self {
            toggle_settle: WRITE_SETTLE,
            ..Self::with_poll_delay(Duration::from_millis(120))
        }
    }

    /// A controller with the given readback delay that writes EQ on/off changes at once.
    pub fn with_poll_delay(poll_delay: Duration) -> Self {
        Self {
            poll_delay,
            device_fingerprint: None,
            supported_slots: ONBOARD_EQ_SLOT_COUNT as u8,
            confirmed_active_slot: None,
            active_cue_seq: 0,
            hardware_slots: [
                HardwareSlotState::unknown(1),
                HardwareSlotState::unknown(2),
                HardwareSlotState::unknown(3),
            ],
            validated_slots: [None, None, None],
            bypassed_slot: None,
            pending_writes: [None, None, None],
            backup: None,
            write_block_reason: None,
            toggle_settle: Duration::ZERO,
            seen_enabled: None,
            toggle_hold_until: None,
            flash_writes: 0,
        }
    }

    /// Clear transient hardware inventory when USB disconnects or a different headset connects.
    /// Keeps `pending_writes` when the same device sleeps/reconnects, clears them on a different unit.
    pub fn reset_connection(&mut self, clear_pending: bool) {
        self.confirmed_active_slot = None;
        self.hardware_slots = [
            HardwareSlotState::unknown(1),
            HardwareSlotState::unknown(2),
            HardwareSlotState::unknown(3),
        ];
        self.validated_slots = [None, None, None];
        self.write_block_reason = None;
        if clear_pending {
            self.device_fingerprint = None;
            self.backup = None;
            self.bypassed_slot = None;
            self.pending_writes = [None, None, None];
            self.seen_enabled = None;
            self.toggle_hold_until = None;
        }
    }

    /// Associate a pending edit with its exact target slot (`1..=3`) so a wheel turn or sleep
    /// cycle can never apply it to a different slot.
    pub fn queue_slot_write(&mut self, write: PendingSlotWrite) {
        if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&write.slot) {
            return;
        }
        let idx = write.slot as usize - 1;
        self.pending_writes[idx] = Some(write);
    }

    pub fn has_pending_writes(&self) -> bool {
        self.pending_writes.iter().any(Option::is_some)
    }

    /// When an EQ on/off change that is waiting out its settle window may be written. The
    /// caller syncs again at that moment; the time can already be past.
    pub fn write_hold_deadline(&self) -> Option<Instant> {
        self.toggle_hold_until
    }

    fn record_flash_write(&mut self, slot: u8) {
        self.flash_writes += 1;
        log_info!(
            "Slot {slot} written (flash write #{} this session)",
            self.flash_writes
        );
    }

    pub fn all_slots_validated(&self) -> bool {
        self.supported_slots >= 1
            && (1..=self.supported_slots)
                .all(|idx| self.validated_slots[idx as usize - 1].is_some())
    }

    pub fn state_snapshot(&self, cfg: &Config, live: bool) -> OnboardProfilesState {
        let mut slots = self.hardware_slots.clone();
        for idx in 1..=ONBOARD_EQ_SLOT_COUNT as u8 {
            let i = idx as usize - 1;
            if idx > self.supported_slots {
                slots[i].status = SlotSyncStatus::Unsupported;
                continue;
            }
            if matches!(
                slots[i].status,
                SlotSyncStatus::Invalid | SlotSyncStatus::Unsupported
            ) {
                continue;
            }
            if self.pending_writes[i].is_some() {
                slots[i].status = SlotSyncStatus::Pending;
            } else if self.bypassed_slot == Some(idx)
                || (!cfg.enabled && cfg.onboard_slot == idx && live)
            {
                slots[i].status = SlotSyncStatus::Bypassed;
            } else if self.validated_slots[i].is_some() {
                slots[i].status = SlotSyncStatus::Synced;
            } else {
                slots[i].status = SlotSyncStatus::Unknown;
            }
        }

        let confirmed = live
            .then_some(self.confirmed_active_slot)
            .flatten()
            .filter(|&s| (1..=self.supported_slots).contains(&s));
        let active_cue = confirmed.map(|slot| ActiveProfileCue {
            slot,
            color: cfg.slot_color(slot),
            change_seq: self.active_cue_seq,
        });

        let ready_to_write =
            live && self.all_slots_validated() && self.write_block_reason.is_none();

        OnboardProfilesState {
            supported_slots: self.supported_slots,
            confirmed_active_slot: confirmed,
            active_cue,
            slots,
            ready_to_write,
            backup: self.backup.clone(),
            write_block_reason: self.write_block_reason.clone(),
        }
    }

    fn record_confirmed_slot(&mut self, slot: u8) {
        if self.confirmed_active_slot != Some(slot) {
            self.confirmed_active_slot = Some(slot);
            self.active_cue_seq = self.active_cue_seq.wrapping_add(1);
        }
    }

    fn refresh_hardware_inventory<T: HidTransport>(
        &mut self,
        dev: &mut T,
        info: &DeviceInfo,
        audio: &GenericAudioSettings,
        backup_dir: &Path,
    ) -> Result<bool, EngineError> {
        let fp = match device_fingerprint(&info.serial) {
            Ok(fp) => fp,
            Err(e) => {
                self.write_block_reason = Some(e.to_string());
                return Ok(false);
            }
        };
        if self
            .device_fingerprint
            .as_deref()
            .is_some_and(|prev| prev != fp.as_str())
        {
            self.reset_connection(true);
        }
        self.device_fingerprint = Some(fp.clone());

        let supported = match validate_onboard_capabilities(audio) {
            Ok(n) => n,
            Err(e) => {
                self.supported_slots = audio
                    .playback_total_onboard_eq
                    .min(ONBOARD_EQ_SLOT_COUNT as u8);
                self.write_block_reason = Some(e.to_string());
                for idx in 1..=ONBOARD_EQ_SLOT_COUNT as u8 {
                    let i = idx as usize - 1;
                    self.validated_slots[i] = None;
                    self.hardware_slots[i] = HardwareSlotState {
                        index: idx,
                        status: if idx > self.supported_slots {
                            SlotSyncStatus::Unsupported
                        } else {
                            SlotSyncStatus::Invalid
                        },
                        hardware_gains_db: None,
                        error: Some(e.to_string()),
                    };
                }
                return Ok(false);
            }
        };
        self.supported_slots = supported;
        self.write_block_reason = None;

        let mut all_valid = true;
        for idx in 1..=ONBOARD_EQ_SLOT_COUNT as u8 {
            let i = idx as usize - 1;
            if idx > supported {
                self.validated_slots[i] = None;
                self.hardware_slots[i] = HardwareSlotState {
                    index: idx,
                    status: SlotSyncStatus::Unsupported,
                    hardware_gains_db: None,
                    error: Some(format!("Headset supports {supported} onboard slot(s)")),
                };
                continue;
            }
            match query_validated_onboard_eq(dev, idx) {
                Ok(slot) => {
                    let gains = slot.gains_db();
                    self.validated_slots[i] = Some(slot);
                    self.hardware_slots[i] = HardwareSlotState {
                        index: idx,
                        status: SlotSyncStatus::Synced,
                        hardware_gains_db: Some(gains),
                        error: None,
                    };
                }
                Err(EngineError::Hid(HidError::Disconnected)) => {
                    return Err(EngineError::Hid(HidError::Disconnected));
                }
                Err(e) => {
                    all_valid = false;
                    let msg = e.to_string();
                    self.validated_slots[i] = None;
                    self.hardware_slots[i] = HardwareSlotState {
                        index: idx,
                        status: SlotSyncStatus::Invalid,
                        hardware_gains_db: None,
                        error: Some(msg.clone()),
                    };
                    if self.write_block_reason.is_none() {
                        self.write_block_reason =
                            Some(format!("Slot {idx} validation failed: {msg}"));
                    }
                }
            }
        }

        match load_backup_for_fingerprint(backup_dir, &fp, supported) {
            Ok(existing) => self.backup = existing.map(|b| b.info()),
            Err(e) => {
                self.backup = None;
                if self.write_block_reason.is_none() {
                    self.write_block_reason = Some(e.to_string());
                }
                all_valid = false;
            }
        }

        Ok(all_valid)
    }

    fn ensure_backup(
        &mut self,
        backup_dir: &Path,
        info: &DeviceInfo,
        active_slot: u8,
    ) -> Result<(), EngineError> {
        if !self.all_slots_validated() {
            let reason = self.write_block_reason.clone().unwrap_or_else(|| {
                "All supported onboard slots must be validated before writing".to_owned()
            });
            return Err(EngineError::BackupFailed(reason));
        }
        let validated: Vec<OnboardEqSlot> = (1..=self.supported_slots)
            .filter_map(|idx| self.validated_slots[idx as usize - 1].clone())
            .collect();
        match ensure_backup_before_write(
            backup_dir,
            info,
            active_slot,
            self.supported_slots,
            &validated,
        ) {
            Ok(info) => {
                self.backup = Some(info);
                Ok(())
            }
            Err(e) => {
                self.write_block_reason = Some(e.to_string());
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write_validated_slot<T: HidTransport>(
        &mut self,
        dev: &mut T,
        backup_dir: &Path,
        info: &DeviceInfo,
        active_slot: u8,
        target_slot: u8,
        gains_db: &[f32; 10],
        cfg: &Config,
        force: bool,
    ) -> Result<bool, EngineError> {
        if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&target_slot) {
            return Err(EngineError::Protocol(
                crate::protocol::ProtocolError::InvalidSlot(target_slot),
            ));
        }
        if target_slot > self.supported_slots {
            return Err(EngineError::UnsupportedSlot {
                slot: target_slot,
                supported: self.supported_slots,
            });
        }
        if !self.all_slots_validated() || self.write_block_reason.is_some() {
            return Err(EngineError::InvalidOnboardCapabilities(
                self.write_block_reason
                    .clone()
                    .unwrap_or_else(|| "Onboard slots are not validated".to_owned()),
            ));
        }

        // The stored curve keeps the user's shape; what reaches the slot may be lowered for
        // headroom. Both the write and the "already written" check use those bytes.
        let desired_bands = gains_to_wire_bands(&cfg.gains_to_write(gains_db));
        let already_matches = self.validated_slots[target_slot as usize - 1]
            .as_ref()
            .is_some_and(|s| s.bands == desired_bands);
        if !force && already_matches {
            return Ok(false);
        }

        // Preserve a per-device backup before the first overwrite.
        self.ensure_backup(backup_dir, info, active_slot)?;

        let (updated, written) = write_onboard_slot_bands_with_delay(
            dev,
            target_slot,
            &desired_bands,
            cfg.with_depop,
            force,
            self.poll_delay,
        )?;
        let gains = updated.gains_db();
        self.validated_slots[target_slot as usize - 1] = Some(updated);
        self.hardware_slots[target_slot as usize - 1] = HardwareSlotState {
            index: target_slot,
            status: SlotSyncStatus::Synced,
            hardware_gains_db: Some(gains),
            error: None,
        };
        if written {
            self.record_flash_write(target_slot);
        }
        Ok(written)
    }

    fn restore_bypassed_slot_if_needed<T: HidTransport>(
        &mut self,
        dev: &mut T,
        cfg: &Config,
        info: &DeviceInfo,
        backup_dir: &Path,
        active_slot: u8,
        target_slot: u8,
    ) -> Result<u8, EngineError> {
        let Some(old_slot) = self.bypassed_slot else {
            return Ok(0);
        };
        // Restore old slot when un-bypassing OR when switching away to another slot.
        if !cfg.enabled && target_slot == old_slot {
            return Ok(0);
        }
        let restore_gains = cfg.slot_desired_gains(old_slot).unwrap_or(cfg.gains_db);
        let written = self.write_validated_slot(
            dev,
            backup_dir,
            info,
            active_slot,
            old_slot,
            &restore_gains,
            cfg,
            false,
        )?;
        self.bypassed_slot = None;
        Ok(u8::from(written))
    }

    /// Synchronize multi-slot onboard profiles with the headset.
    ///
    /// - In follow mode (`!cfg.lock_active_profile`), honors the physical station's active slot
    ///   unless `explicit_select_slot` is `Some(target)`.
    /// - In lock mode (`cfg.lock_active_profile`), keeps hardware pinned to `cfg.onboard_slot`.
    /// - Applies any queued slot writes to their exact intended slots only.
    /// - Never writes defaults over unmanaged slots (`gains_db: None`).
    /// - Preserves stored curves during bypass and never leaks a flat curve to another slot.
    /// - Holds EQ on/off writes until the toggle settle window has passed, so the final state of
    ///   the window is written and off→on writes nothing. `force` writes at once.
    pub fn sync<T: HidTransport>(
        &mut self,
        dev: &mut T,
        cfg: &mut Config,
        info: &DeviceInfo,
        backup_dir: &Path,
        force: bool,
        explicit_select_slot: Option<u8>,
    ) -> Result<ProfileSyncOutcome, EngineError> {
        if info.mcu_fw < MIN_HW_EQ_MCU_FW {
            return Err(EngineError::UnsupportedFirmware {
                actual: info.mcu_fw,
                min_required: MIN_HW_EQ_MCU_FW,
            });
        }

        let now = Instant::now();
        if self.seen_enabled.is_some_and(|seen| seen != cfg.enabled) {
            self.toggle_hold_until = Some(now + self.toggle_settle);
        }
        self.seen_enabled = Some(cfg.enabled);
        if force || self.toggle_hold_until.is_some_and(|until| now >= until) {
            self.toggle_hold_until = None;
        }
        let hold_toggle = self.toggle_hold_until.is_some();

        let led_brightness = query_led_brightness(dev);
        let rf_connected = query_rf_connected(dev)?;
        if !rf_connected {
            self.confirmed_active_slot = None;
            let profiles = self.state_snapshot(cfg, false);
            return Ok(ProfileSyncOutcome {
                snapshot: HeadsetSnapshot {
                    info: info.clone(),
                    rf_connected: false,
                    audio_settings: None,
                    active_slot: None,
                    all_slots: [None, None, None],
                    battery: None,
                    prompt_mode: None,
                    led_brightness,
                },
                profiles,
                bands_written: 0,
                slot_switched: false,
                prompt_updated: false,
                config_changed: false,
            });
        }

        let mut audio = query_live_audio(dev)?;
        dev.discard_eq_notifications();
        let all_valid = self.refresh_hardware_inventory(dev, info, &audio, backup_dir)?;

        // Validate an explicit slot selection before applying any flash writes.
        if let Some(explicit) = explicit_select_slot {
            if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&explicit) {
                return Err(EngineError::Protocol(
                    crate::protocol::ProtocolError::InvalidSlot(explicit),
                ));
            }
            if explicit > self.supported_slots {
                return Err(EngineError::UnsupportedSlot {
                    slot: explicit,
                    supported: self.supported_slots,
                });
            }
        }

        let mut bands_written = 0u8;
        let mut slot_switched = false;
        let mut config_changed = false;

        // 1. Apply any pending slot-targeted writes (e.g. sleeping edits or UI edits) to their
        //    exact intended slots only.
        if all_valid {
            for idx in 1..=self.supported_slots {
                let i = idx as usize - 1;
                if let Some(pending) = self.pending_writes[i].clone() {
                    let wrote = self.write_validated_slot(
                        dev,
                        backup_dir,
                        info,
                        audio.playback_eq_index,
                        pending.slot,
                        &pending.gains_db,
                        cfg,
                        pending.force,
                    )?;
                    if wrote {
                        bands_written += 1;
                    }
                    if self.bypassed_slot == Some(pending.slot) {
                        self.bypassed_slot = None;
                    }
                    cfg.set_slot_curve(pending.slot, &pending.name, pending.gains_db);
                    config_changed = true;
                    self.pending_writes[i] = None;
                }
            }
        }

        // 2. Adopt unmanaged hardware slots into config without issuing any flash writes.
        if all_valid {
            for idx in 1..=self.supported_slots {
                let i = idx as usize - 1;
                if let Some(hw) = &self.validated_slots[i] {
                    // Never overwrite a slot's preserved curve with flat bypass bytes.
                    if self.bypassed_slot == Some(idx) {
                        continue;
                    }
                    if cfg.slot_desired_gains(idx).is_none() {
                        cfg.adopt_hardware_slot_if_unmanaged(idx, hw.gains_db());
                        config_changed = true;
                    }
                }
            }
        }

        // 3. Decide active slot: explicit request > lock mode > follow physical headset.
        let hw_active = audio.playback_eq_index;
        let target_slot = if let Some(explicit) = explicit_select_slot {
            if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&explicit) {
                return Err(EngineError::Protocol(
                    crate::protocol::ProtocolError::InvalidSlot(explicit),
                ));
            }
            if explicit > self.supported_slots {
                return Err(EngineError::UnsupportedSlot {
                    slot: explicit,
                    supported: self.supported_slots,
                });
            }
            explicit
        } else if cfg.lock_active_profile {
            let locked = cfg.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
            if locked > self.supported_slots {
                return Err(EngineError::UnsupportedSlot {
                    slot: locked,
                    supported: self.supported_slots,
                });
            }
            locked
        } else if (1..=self.supported_slots).contains(&hw_active) {
            hw_active
        } else {
            cfg.onboard_slot.clamp(1, self.supported_slots.max(1))
        };

        // 4. Restore a previously bypassed slot if un-bypassed or switching away to another slot.
        if all_valid {
            if let Some(old_bypassed) = self.bypassed_slot
                && target_slot != old_bypassed
                && !cfg.enabled
            {
                // Switching away from a bypassed slot exits bypass rather than leaking flat.
                cfg.enabled = true;
                config_changed = true;
            }
            if !hold_toggle {
                bands_written += self.restore_bypassed_slot_if_needed(
                    dev,
                    cfg,
                    info,
                    backup_dir,
                    hw_active,
                    target_slot,
                )?;
            }
        }

        // 5. Switch active hardware index ONLY when needed (0 flash writes).
        if (1..=self.supported_slots).contains(&target_slot) && audio.playback_eq_index != target_slot
        {
            let (confirmed_audio, switched) =
                select_onboard_slot_with_delay(dev, target_slot, self.poll_delay)?;
            audio = confirmed_audio;
            slot_switched = switched;
        }

        // 6. Keep config's active slot view aligned with the confirmed hardware slot.
        let confirmed_slot = audio.playback_eq_index;
        if (1..=self.supported_slots).contains(&confirmed_slot) {
            self.record_confirmed_slot(confirmed_slot);
            if cfg.onboard_slot != confirmed_slot {
                let hw_gains = self.validated_slots[confirmed_slot as usize - 1]
                    .as_ref()
                    .map(OnboardEqSlot::gains_db);
                cfg.select_active_slot(confirmed_slot, hw_gains);
                if !cfg.enabled {
                    cfg.enabled = true;
                }
                config_changed = true;
            }
        }

        // 7. Apply active-slot bypass or forced write ONLY to the active slot, after backup.
        if all_valid && !hold_toggle && (1..=self.supported_slots).contains(&confirmed_slot) {
            if !cfg.enabled {
                // Preserve real curve in config before writing flat 0 dB to this slot only.
                if cfg.slot_desired_gains(confirmed_slot).is_none()
                    && let Some(hw) = &self.validated_slots[confirmed_slot as usize - 1]
                {
                    cfg.adopt_hardware_slot_if_unmanaged(confirmed_slot, hw.gains_db());
                    config_changed = true;
                }
                let wrote = self.write_validated_slot(
                    dev,
                    backup_dir,
                    info,
                    confirmed_slot,
                    confirmed_slot,
                    &[0.0; 10],
                    cfg,
                    force,
                )?;
                if wrote {
                    bands_written += 1;
                }
                self.bypassed_slot = Some(confirmed_slot);
            } else if force {
                let desired = cfg
                    .slot_desired_gains(confirmed_slot)
                    .unwrap_or(cfg.gains_db);
                let wrote = self.write_validated_slot(
                    dev,
                    backup_dir,
                    info,
                    confirmed_slot,
                    confirmed_slot,
                    &desired,
                    cfg,
                    true,
                )?;
                if wrote {
                    bands_written += 1;
                }
            }
        }

        // 8. Sync prompt sound mode if changed.
        let mut prompt_updated = false;
        let current_prompt = query_prompt_sound(dev);
        let prompt_mode = if force || current_prompt != Some(cfg.prompt_mode) {
            if set_prompt_sound(dev, cfg.prompt_mode).is_ok() {
                prompt_updated = true;
                Some(cfg.prompt_mode)
            } else {
                current_prompt
            }
        } else {
            current_prompt
        };

        let battery = query_battery(dev);
        let active_slot = (1..=self.supported_slots)
            .contains(&confirmed_slot)
            .then(|| self.validated_slots[confirmed_slot as usize - 1].clone())
            .flatten();
        // A slot switch can turn EQ back on; that is not a toggle to wait for.
        self.seen_enabled = Some(cfg.enabled);
        let profiles = self.state_snapshot(cfg, true);

        Ok(ProfileSyncOutcome {
            snapshot: HeadsetSnapshot {
                info: info.clone(),
                rf_connected: true,
                audio_settings: Some(audio),
                active_slot,
                all_slots: self.validated_slots.clone(),
                battery,
                prompt_mode,
                led_brightness,
            },
            profiles,
            bands_written,
            slot_switched,
            prompt_updated,
            config_changed,
        })
    }

    /// Handle a physical station wheel slot event (`FB 1A`) without oscillation:
    /// coalesces rapid turns, confirms the true active slot via `61 02`, follows when unlocked,
    /// and restores the locked slot when locked.
    pub fn handle_physical_slot_change<T: HidTransport>(
        &mut self,
        dev: &mut T,
        cfg: &mut Config,
        info: &DeviceInfo,
        backup_dir: &Path,
    ) -> Result<ProfileSyncOutcome, EngineError> {
        // Coalesce bursty notifications and confirm via live 61 02 read.
        dev.discard_eq_notifications();
        let _ = read_live_audio(dev)?;
        self.sync(dev, cfg, info, backup_dir, false, None)
    }

    /// Explicitly select an onboard slot without rewriting flash bands.
    /// Restores a previously bypassed slot first so flat curves never leak or destroy stored curves.
    pub fn select_slot<T: HidTransport>(
        &mut self,
        dev: &mut T,
        cfg: &mut Config,
        info: &DeviceInfo,
        backup_dir: &Path,
        target_slot: u8,
    ) -> Result<ProfileSyncOutcome, EngineError> {
        self.sync(dev, cfg, info, backup_dir, false, Some(target_slot))
    }

    /// Write bands to one specific onboard slot (`1..=3`), optionally selecting it.
    /// When `activate == false` (e.g. flushing an edit to Slot 1 after a wheel turn to Slot 2),
    /// writes ONLY Slot 1 and preserves the current active slot.
    pub fn write_slot<T: HidTransport>(
        &mut self,
        dev: &mut T,
        cfg: &mut Config,
        info: &DeviceInfo,
        backup_dir: &Path,
        write: PendingSlotWrite,
        activate: bool,
    ) -> Result<ProfileSyncOutcome, EngineError> {
        let slot = write.slot;
        if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&slot) {
            return Err(EngineError::Protocol(
                crate::protocol::ProtocolError::InvalidSlot(slot),
            ));
        }
        self.queue_slot_write(write);
        let explicit = activate.then_some(slot);
        let outcome = self.sync(dev, cfg, info, backup_dir, false, explicit)?;
        // If the headset was live but validation blocked writing, do not keep a stale live write
        // queued to fire unexpectedly later; only sleeping/offline edits stay deferred.
        if outcome.snapshot.rf_connected && !outcome.profiles.ready_to_write {
            self.pending_writes[slot as usize - 1] = None;
        }
        Ok(outcome)
    }

    /// Write whatever is still waiting (an EQ on/off change in its settle window, queued slot
    /// writes) right away, for example before the daemon quits. `None` when nothing waits.
    pub fn flush_pending<T: HidTransport>(
        &mut self,
        dev: &mut T,
        cfg: &mut Config,
        info: &DeviceInfo,
        backup_dir: &Path,
    ) -> Result<Option<ProfileSyncOutcome>, EngineError> {
        if self.toggle_hold_until.is_none() && !self.has_pending_writes() {
            return Ok(None);
        }
        self.toggle_hold_until = None;
        self.seen_enabled = Some(cfg.enabled);
        self.sync(dev, cfg, info, backup_dir, false, None).map(Some)
    }

    /// Deliberately restore the saved per-device pre-overwrite backup to the connected headset.
    pub fn restore_backup<T: HidTransport>(
        &mut self,
        dev: &mut T,
        cfg: &mut Config,
        info: &DeviceInfo,
        backup_dir: &Path,
    ) -> Result<RestoreOutcome, EngineError> {
        let outcome =
            restore_device_backup(dev, backup_dir, info, cfg.with_depop, self.poll_delay)?;
        for &slot in &outcome.written_slots {
            self.record_flash_write(slot);
        }
        self.pending_writes = [None, None, None];
        self.bypassed_slot = None;
        self.toggle_hold_until = None;
        self.write_block_reason = None;
        self.backup = Some(outcome.backup.clone());
        self.supported_slots = outcome.backup.slot_count;
        for idx in 1..=ONBOARD_EQ_SLOT_COUNT as u8 {
            let i = idx as usize - 1;
            if let Some(slot) = &outcome.restored_slots[i] {
                let gains = slot.gains_db();
                self.validated_slots[i] = Some(slot.clone());
                self.hardware_slots[i] = HardwareSlotState {
                    index: idx,
                    status: SlotSyncStatus::Synced,
                    hardware_gains_db: Some(gains),
                    error: None,
                };
                let label = cfg
                    .matching_preset_name(&gains)
                    .unwrap_or_else(|| format!("Slot {idx}"));
                cfg.set_slot_curve(idx, label, gains);
            }
        }
        cfg.enabled = true;
        self.seen_enabled = Some(true);
        let active = outcome.audio.playback_eq_index;
        let active_gains = outcome.restored_slots[active as usize - 1]
            .as_ref()
            .map(OnboardEqSlot::gains_db);
        cfg.select_active_slot(active, active_gains);
        self.record_confirmed_slot(active);
        Ok(outcome)
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        BatteryInfo, CMD_GENERIC_AUDIO, CMD_ONBOARD_EQ, CMD_PROMPT_SOUND, EQ_TYPE_PLAYBACK,
        FILTER_TYPE_BIQUAD, ONBOARD_EQ_FREQUENCIES, PromptSoundMode, REPORT_LEN, RESP_DEVICE_INFO,
        RESP_GENERIC_AUDIO, RESP_LED_BRIGHTNESS, RESP_ONBOARD_EQ, RESP_PROMPT_SOUND,
        RESP_RF_BATTERY, RESP_RF_CONNECTION, SUB_DEVICE_INFO_GET, SUB_GENERIC_AUDIO_GET,
        SUB_GENERIC_AUDIO_SET, SUB_LED_BRIGHTNESS_GET, SUB_ONBOARD_EQ_GET, SUB_ONBOARD_EQ_SET,
        SUB_PROMPT_SOUND_GET, SUB_PROMPT_SOUND_SET, SUB_RF_BATTERY_GET, SUB_RF_CONNECTION_GET,
        WireEqBand, parse_onboard_eq, profile_mask_for_slot,
    };

    type ReportMutator = Box<dyn Fn(&mut [u8; REPORT_LEN])>;

    struct FakeHeadset {
        info: DeviceInfo,
        rf_connected: bool,
        audio: GenericAudioSettings,
        slots: [OnboardEqSlot; 3],
        prompt: PromptSoundMode,
        led_brightness: u8,
        // Fault injection
        bad_slot_read: Option<(u8, ReportMutator)>,
        unreadable_slot: Option<u8>,
        fail_eq_write_readback: bool,
        // Observability counters
        eq_writes: Vec<u8>,
        audio_writes: Vec<[u8; REPORT_LEN]>,
        eq_notifications_discarded: usize,
    }

    impl FakeHeadset {
        fn with_three_curves(
            serial: &str,
            c1: [f32; 10],
            c2: [f32; 10],
            c3: [f32; 10],
            active_slot: u8,
        ) -> Self {
            let make_slot = |idx: u8, gains: [f32; 10]| OnboardEqSlot {
                profile_mask: profile_mask_for_slot(idx).unwrap(),
                eq_type: EQ_TYPE_PLAYBACK,
                eq_index: idx,
                bands: gains_to_wire_bands(&gains),
            };
            Self {
                info: DeviceInfo {
                    serial: serial.to_owned(),
                    mcu_fw: 24873,
                    headset_fw: 0x3129,
                },
                rf_connected: true,
                audio: GenericAudioSettings {
                    features_l: 0x5A,
                    features_h: 0x00,
                    microphone_muted: true,
                    microphone_level: 17,
                    microphone_polar_pattern: 1,
                    global_filter_high_pass: true,
                    global_filter_low_pass: false,
                    sidetone_enabled: true,
                    sidetone_level: 9,
                    balance_enabled: false,
                    balance_level: 0,
                    chat_mix_level: 126,
                    playback_unmuted: true,
                    playback_level: 16,
                    playback_eq_index: active_slot,
                    microphone_eq_index: 0,
                    playback_eq_step: 1,
                    microphone_eq_step: 1,
                    playback_total_onboard_eq: 3,
                    microphone_total_onboard_eq: 0,
                    playback_total_bands: 10,
                    microphone_total_bands: 0,
                    reverse_mute_lighting: false,
                },
                slots: [make_slot(1, c1), make_slot(2, c2), make_slot(3, c3)],
                prompt: PromptSoundMode::Tone,
                led_brightness: 50,
                bad_slot_read: None,
                unreadable_slot: None,
                fail_eq_write_readback: false,
                eq_writes: Vec::new(),
                audio_writes: Vec::new(),
                eq_notifications_discarded: 0,
            }
        }

        fn encode_audio(&self) -> [u8; REPORT_LEN] {
            let s = &self.audio;
            let mut raw = [0u8; REPORT_LEN];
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

        fn encode_slot(&self, slot: &OnboardEqSlot) -> [u8; REPORT_LEN] {
            let mut raw = [0u8; REPORT_LEN];
            raw[0] = RESP_ONBOARD_EQ;
            raw[1] = SUB_ONBOARD_EQ_GET;
            let [mlo, mhi] = slot.profile_mask.to_le_bytes();
            raw[2] = mlo;
            raw[3] = mhi;
            raw[4] = slot.eq_type;
            raw[5] = slot.eq_index;
            for (i, b) in slot.bands.iter().enumerate() {
                let base = 6 + i * 5;
                let [flo, fhi] = b.frequency_hz.to_le_bytes();
                raw[base] = b.gain_byte0;
                raw[base + 1] = b.gain_byte1;
                raw[base + 2] = flo;
                raw[base + 3] = fhi;
                raw[base + 4] = b.filter_type;
            }
            raw
        }
    }

    impl HidTransport for FakeHeadset {
        fn transact(
            &mut self,
            request: &[u8; REPORT_LEN],
            expected_report: u8,
            expected_sub: u8,
            _timeout_ms: u32,
        ) -> Result<[u8; REPORT_LEN], HidError> {
            match (expected_report, expected_sub) {
                (RESP_DEVICE_INFO, SUB_DEVICE_INFO_GET) => {
                    let mut raw = [0u8; REPORT_LEN];
                    raw[0] = RESP_DEVICE_INFO;
                    raw[1] = SUB_DEVICE_INFO_GET;
                    let bytes = self.info.serial.as_bytes();
                    let n = bytes.len().min(16);
                    raw[2..2 + n].copy_from_slice(&bytes[..n]);
                    raw[43..45].copy_from_slice(&self.info.mcu_fw.to_le_bytes());
                    raw[47..49].copy_from_slice(&self.info.headset_fw.to_le_bytes());
                    Ok(raw)
                }
                (RESP_RF_CONNECTION, SUB_RF_CONNECTION_GET) => {
                    let mut raw = [0u8; REPORT_LEN];
                    raw[0] = RESP_RF_CONNECTION;
                    raw[1] = SUB_RF_CONNECTION_GET;
                    raw[2] = u8::from(self.rf_connected);
                    Ok(raw)
                }
                (RESP_GENERIC_AUDIO, SUB_GENERIC_AUDIO_GET) => Ok(self.encode_audio()),
                (RESP_ONBOARD_EQ, SUB_ONBOARD_EQ_GET) => {
                    let idx = request[4];
                    if self.unreadable_slot == Some(idx) {
                        return Err(HidError::Timeout { op: "onboard EQ" });
                    }
                    let slot = &self.slots[idx.clamp(1, 3) as usize - 1];
                    let mut raw = self.encode_slot(slot);
                    if let Some((bad_idx, ref mutate)) = self.bad_slot_read
                        && bad_idx == idx
                    {
                        mutate(&mut raw);
                    }
                    Ok(raw)
                }
                (RESP_PROMPT_SOUND, SUB_PROMPT_SOUND_GET) => {
                    let mut raw = [0u8; REPORT_LEN];
                    raw[0] = RESP_PROMPT_SOUND;
                    raw[1] = SUB_PROMPT_SOUND_GET;
                    raw[2] = self.prompt.as_u8();
                    Ok(raw)
                }
                (RESP_LED_BRIGHTNESS, SUB_LED_BRIGHTNESS_GET) => {
                    let mut raw = [0u8; REPORT_LEN];
                    raw[0] = RESP_LED_BRIGHTNESS;
                    raw[1] = SUB_LED_BRIGHTNESS_GET;
                    raw[2] = crate::protocol::brightness_percent_to_raw(self.led_brightness);
                    Ok(raw)
                }
                (RESP_RF_BATTERY, SUB_RF_BATTERY_GET) => {
                    let mut raw = [0u8; REPORT_LEN];
                    raw[0] = RESP_RF_BATTERY;
                    raw[1] = SUB_RF_BATTERY_GET;
                    raw[2] = 72;
                    raw[3] = 0;
                    Ok(raw)
                }
                _ => Err(HidError::Timeout { op: "unexpected" }),
            }
        }

        fn write_and_wait_ack(
            &mut self,
            request: &[u8; REPORT_LEN],
            _timeout_ms: u32,
        ) -> Result<(), HidError> {
            match (request[0], request[1]) {
                (CMD_ONBOARD_EQ, SUB_ONBOARD_EQ_SET) => {
                    let idx = request[5];
                    self.eq_writes.push(idx);
                    if !self.fail_eq_write_readback && (1..=3).contains(&idx) {
                        let mut parsed_raw = *request;
                        parsed_raw[0] = RESP_ONBOARD_EQ;
                        parsed_raw[1] = SUB_ONBOARD_EQ_GET;
                        let slot = parse_onboard_eq(&parsed_raw).unwrap();
                        self.slots[idx as usize - 1] = slot;
                    }
                }
                (CMD_GENERIC_AUDIO, SUB_GENERIC_AUDIO_SET) => {
                    self.audio_writes.push(*request);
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
                (CMD_PROMPT_SOUND, SUB_PROMPT_SOUND_SET) => {
                    self.prompt = PromptSoundMode::from_u8(request[2]);
                }
                _ => {}
            }
            Ok(())
        }

        fn take_battery_notification(&mut self) -> Option<BatteryInfo> {
            None
        }

        fn discard_audio_notifications(&mut self) {}

        fn discard_eq_notifications(&mut self) {
            self.eq_notifications_discarded += 1;
        }

        fn take_rf_disconnect(&mut self) -> bool {
            false
        }
    }

    fn temp_backup_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hyperx-eq-hx03-{tag}-{}-{}",
            std::process::id(),
            unix_now()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    const CURVE_A: [f32; 10] = [6.0, 4.0, 2.0, 0.0, 0.0, 1.0, 2.5, 4.0, 4.5, 5.0];
    const CURVE_B: [f32; 10] = [-2.5, -2.0, -1.5, -0.5, 0.5, 1.5, 3.0, 4.5, 3.0, 1.0];
    const CURVE_C: [f32; 10] = [4.5, 3.5, 1.5, 0.5, -0.5, -0.5, 0.5, 1.0, 1.5, 1.0];

    #[test]
    fn sha256_matches_nist_vectors_and_fingerprint_hides_raw_serial() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let fp = device_fingerprint("UNIT-ALPHA-999").unwrap();
        assert_eq!(fp.len(), 64);
        assert!(!fp.contains("UNIT"));
        assert!(!fp.contains("999"));
        assert!(device_fingerprint("   ").is_err());
    }

    #[test]
    fn three_distinct_curves_load_without_writes_and_select_only_changes_active_index() {
        let dir = temp_backup_dir("three-curves");
        let mut dev = FakeHeadset::with_three_curves("UNIT0001", CURVE_A, CURVE_B, CURVE_C, 1);
        // These checks compare raw slot bytes; headroom has its own tests below.
        let mut cfg = Config {
            prevent_clipping: false,
            ..Config::default()
        };
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let info = dev.info.clone();

        // First sync loads all 3 real curves with ZERO flash writes and ZERO audio writes.
        let out = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(out.bands_written, 0);
        assert!(!out.slot_switched);
        assert!(dev.eq_writes.is_empty());
        assert!(dev.audio_writes.is_empty());
        assert_eq!(cfg.slot_desired_gains(1), Some(CURVE_A));
        assert_eq!(cfg.slot_desired_gains(2), Some(CURVE_B));
        assert_eq!(cfg.slot_desired_gains(3), Some(CURVE_C));
        assert_eq!(out.profiles.confirmed_active_slot, Some(1));
        assert_eq!(out.profiles.active_cue.unwrap().slot, 1);
        assert_eq!(out.profiles.active_cue.unwrap().color, cfg.slot_color(1));
        let seq1 = out.profiles.active_cue.unwrap().change_seq;

        // Selecting populated slot 2 changes active index ONLY (0 flash writes, 1 audio write)
        // and preserves mic mute, gain, sidetone, volume, and chat mix.
        let audio_before = dev.audio.clone();
        let sel = ctrl.select_slot(&mut dev, &mut cfg, &info, &dir, 2).unwrap();
        assert_eq!(sel.bands_written, 0);
        assert!(sel.slot_switched);
        assert!(dev.eq_writes.is_empty());
        assert_eq!(dev.audio_writes.len(), 1);
        assert_eq!(dev.audio.playback_eq_index, 2);
        assert_eq!(dev.audio.microphone_muted, audio_before.microphone_muted);
        assert_eq!(dev.audio.microphone_level, audio_before.microphone_level);
        assert_eq!(dev.audio.sidetone_enabled, audio_before.sidetone_enabled);
        assert_eq!(dev.audio.sidetone_level, audio_before.sidetone_level);
        assert_eq!(dev.audio.chat_mix_level, audio_before.chat_mix_level);
        assert_eq!(dev.audio.playback_level, audio_before.playback_level);
        assert_eq!(dev.audio.playback_unmuted, audio_before.playback_unmuted);
        assert_eq!(cfg.onboard_slot, 2);
        assert_eq!(cfg.gains_db, CURVE_B);
        assert!(sel.profiles.active_cue.unwrap().change_seq > seq1);

        // Selecting slot 2 a second time causes ZERO extra writes and no cue increment.
        let seq2 = sel.profiles.active_cue.unwrap().change_seq;
        let sel_again = ctrl.select_slot(&mut dev, &mut cfg, &info, &dir, 2).unwrap();
        assert!(!sel_again.slot_switched);
        assert!(dev.eq_writes.is_empty());
        assert_eq!(dev.audio_writes.len(), 1);
        assert_eq!(sel_again.profiles.active_cue.unwrap().change_seq, seq2);

        // Editing slot 2 writes ONLY slot 2, captures pre-overwrite backup first, and preserves 1 & 3.
        let edited_b = [1.0, 2.0, 3.0, 0.0, -1.0, -2.0, 0.0, 1.5, 2.5, 3.5];
        let wr = ctrl
            .write_slot(
                &mut dev,
                &mut cfg,
                &info,
                &dir,
                PendingSlotWrite {
                    slot: 2,
                    name: "Edited Two".to_owned(),
                    gains_db: edited_b,
                    force: false,
                },
                true,
            )
            .unwrap();
        assert_eq!(wr.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![2]);
        assert_eq!(dev.slots[0].gains_db(), CURVE_A);
        assert_eq!(dev.slots[1].gains_db(), edited_b);
        assert_eq!(dev.slots[2].gains_db(), CURVE_C);
        assert!(wr.profiles.backup.is_some());

        // Backup file must NOT contain the raw serial.
        let fp = device_fingerprint(&info.serial).unwrap();
        let backup_text = fs::read_to_string(backup_path_for(&dir, &fp)).unwrap();
        assert!(!backup_text.contains("UNIT0001"));

        // Switch away to slot 3, then deliberately restore: puts original CURVE_B back in slot 2
        // and restores the active index that was backed up (slot 2).
        ctrl.select_slot(&mut dev, &mut cfg, &info, &dir, 3).unwrap();
        assert_eq!(dev.audio.playback_eq_index, 3);
        let restored = ctrl.restore_backup(&mut dev, &mut cfg, &info, &dir).unwrap();
        assert_eq!(restored.slots_written, 1);
        assert!(restored.slot_switched);
        assert_eq!(dev.slots[0].gains_db(), CURVE_A);
        assert_eq!(dev.slots[1].gains_db(), CURVE_B);
        assert_eq!(dev.slots[2].gains_db(), CURVE_C);
        assert_eq!(dev.audio.playback_eq_index, 2);
        assert_eq!(cfg.onboard_slot, 2);
        assert_eq!(cfg.gains_db, CURVE_B);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_reads_failed_backup_cross_device_and_unsupported_slot_block_writes() {
        let dir = temp_backup_dir("validation-guards");
        let mut dev = FakeHeadset::with_three_curves("UNIT-A", CURVE_A, CURVE_B, CURVE_C, 1);
        let mut cfg = Config::default();
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let info = dev.info.clone();

        // 1. Invalid eq_type on slot 2 -> blocks writes completely.
        dev.bad_slot_read = Some((2, Box::new(|raw| raw[4] = 0x02)));
        let res = ctrl
            .write_slot(
                &mut dev,
                &mut cfg,
                &info,
                &dir,
                PendingSlotWrite {
                    slot: 1,
                    name: "Test".to_owned(),
                    gains_db: [1.0; 10],
                    force: false,
                },
                true,
            )
            .unwrap();
        assert_eq!(res.bands_written, 0);
        assert!(!res.profiles.ready_to_write);
        assert_eq!(res.profiles.slots[1].status, SlotSyncStatus::Invalid);
        assert!(dev.eq_writes.is_empty());

        // 2. Wrong returned slot index on slot 3 -> blocks writes.
        dev.bad_slot_read = Some((3, Box::new(|raw| raw[5] = 1)));
        let res = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(!res.profiles.ready_to_write);
        assert_eq!(res.profiles.slots[2].status, SlotSyncStatus::Invalid);
        assert!(dev.eq_writes.is_empty());

        // 3. Wrong frequency on slot 1 band 0 -> blocks writes.
        dev.bad_slot_read = Some((
            1,
            Box::new(|raw| {
                raw[8] = 50;
                raw[9] = 0;
            }),
        ));
        let res = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(!res.profiles.ready_to_write);
        assert_eq!(res.profiles.slots[0].status, SlotSyncStatus::Invalid);
        assert!(dev.eq_writes.is_empty());

        // 4. Unreadable slot 2 -> blocks writes.
        dev.bad_slot_read = None;
        dev.unreadable_slot = Some(2);
        let res = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(!res.profiles.ready_to_write);
        assert_eq!(res.profiles.slots[1].status, SlotSyncStatus::Invalid);
        assert!(dev.eq_writes.is_empty());

        // 5. Unsupported band count in generic audio -> blocks writes.
        dev.unreadable_slot = None;
        dev.audio.playback_total_bands = 5;
        let res = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(!res.profiles.ready_to_write);
        assert!(dev.eq_writes.is_empty());

        // 6. Unsupported slot 3 when device only supports 2 slots.
        dev.audio.playback_total_bands = 10;
        dev.audio.playback_total_onboard_eq = 2;
        let err = ctrl
            .select_slot(&mut dev, &mut cfg, &info, &dir, 3)
            .unwrap_err();
        assert!(matches!(
            err,
            EngineError::UnsupportedSlot {
                slot: 3,
                supported: 2
            }
        ));
        assert!(dev.eq_writes.is_empty());
        assert!(dev.audio_writes.is_empty());

        // 7. Failed backup (backup_dir points to a regular file) blocks flash write!
        dev.audio.playback_total_onboard_eq = 3;
        let blocked_path = temp_backup_dir("blocked-file");
        fs::write(&blocked_path, "not a directory").unwrap();
        let err = ctrl
            .write_slot(
                &mut dev,
                &mut cfg,
                &info,
                &blocked_path,
                PendingSlotWrite {
                    slot: 1,
                    name: "Blocked".to_owned(),
                    gains_db: [2.0; 10],
                    force: false,
                },
                true,
            )
            .unwrap_err();
        assert!(matches!(err, EngineError::BackupFailed(_)));
        assert!(dev.eq_writes.is_empty());
        let _ = fs::remove_file(&blocked_path);

        // 8. Cross-device backup restore is rejected with 0 writes.
        let mut dev_a = FakeHeadset::with_three_curves("UNIT-A", CURVE_A, CURVE_B, CURVE_C, 1);
        let mut ctrl_a = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let mut cfg_a = Config::default();
        let info_a = dev_a.info.clone();
        ctrl_a
            .write_slot(
                &mut dev_a,
                &mut cfg_a,
                &info_a,
                &dir,
                PendingSlotWrite {
                    slot: 1,
                    name: "Edited".to_owned(),
                    gains_db: [1.0; 10],
                    force: false,
                },
                true,
            )
            .unwrap();
        let fp_a = device_fingerprint("UNIT-A").unwrap();
        let backup_a = load_backup_for_fingerprint(&dir, &fp_a, 3).unwrap().unwrap();

        let mut dev_b = FakeHeadset::with_three_curves("UNIT-B", CURVE_C, CURVE_B, CURVE_A, 1);
        let info_b = dev_b.info.clone();
        let err = restore_backup_data(&mut dev_b, &backup_a, &info_b, true, Duration::ZERO)
            .unwrap_err();
        assert!(matches!(err, EngineError::BackupDeviceMismatch));
        assert!(dev_b.eq_writes.is_empty());
        assert!(dev_b.audio_writes.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn follow_vs_lock_missed_event_restart_rapid_turns_sleeping_and_pending_switch() {
        let dir = temp_backup_dir("sync-scenarios");
        let mut dev = FakeHeadset::with_three_curves("UNIT-SYNC", CURVE_A, CURVE_B, CURVE_C, 1);
        let mut cfg = Config {
            prevent_clipping: false,
            ..Config::default()
        };
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let info = dev.info.clone();

        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(!cfg.lock_active_profile);
        assert_eq!(cfg.onboard_slot, 1);

        // Physical wheel turns to slot 3 (rapid turns 1 -> 2 -> 3 coalesced into single 61 02 confirm).
        dev.audio.playback_eq_index = 3;
        let out = ctrl
            .handle_physical_slot_change(&mut dev, &mut cfg, &info, &dir)
            .unwrap();
        assert_eq!(out.bands_written, 0);
        assert!(!out.slot_switched);
        assert_eq!(cfg.onboard_slot, 3);
        assert_eq!(cfg.gains_db, CURVE_C);
        assert!(dev.eq_notifications_discarded >= 1);
        assert!(dev.eq_writes.is_empty());
        assert!(dev.audio_writes.is_empty());

        // Missed notification + periodic resync / app restart in Follow mode:
        // Hardware switched to slot 2 while app was closed; fresh controller adopts slot 2 with 0 writes.
        dev.audio.playback_eq_index = 2;
        let mut restarted_ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let resync = restarted_ctrl
            .sync(&mut dev, &mut cfg, &info, &dir, false, None)
            .unwrap();
        assert_eq!(cfg.onboard_slot, 2);
        assert_eq!(cfg.gains_db, CURVE_B);
        assert_eq!(resync.bands_written, 0);
        assert!(!resync.slot_switched);
        assert!(dev.eq_writes.is_empty());
        assert!(dev.audio_writes.is_empty());

        // Lock active profile = true: physical wheel turn to slot 1 is reversed back to slot 2 (0 flash writes).
        cfg.lock_active_profile = true;
        dev.audio.playback_eq_index = 1;
        let locked = restarted_ctrl
            .handle_physical_slot_change(&mut dev, &mut cfg, &info, &dir)
            .unwrap();
        assert_eq!(locked.bands_written, 0);
        assert!(locked.slot_switched);
        assert_eq!(dev.audio.playback_eq_index, 2);
        assert_eq!(cfg.onboard_slot, 2);
        assert!(dev.eq_writes.is_empty());
        assert_eq!(dev.audio_writes.len(), 1);

        // Sleeping edit on slot 1, then headset wakes up physically on slot 3 in Follow mode:
        // Pending write goes ONLY to slot 1, slot 3 stays active & untouched!
        cfg.lock_active_profile = false;
        dev.rf_connected = false;
        let sleep_gains = [3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0];
        let sleeping = restarted_ctrl
            .write_slot(
                &mut dev,
                &mut cfg,
                &info,
                &dir,
                PendingSlotWrite {
                    slot: 1,
                    name: "Wake One".to_owned(),
                    gains_db: sleep_gains,
                    force: false,
                },
                false,
            )
            .unwrap();
        assert!(!sleeping.snapshot.rf_connected);
        assert_eq!(sleeping.profiles.slots[0].status, SlotSyncStatus::Pending);
        assert!(dev.eq_writes.is_empty());

        // Wake up on slot 3 -> pending edit writes ONLY slot 1, slot 3 becomes active with CURVE_C!
        dev.rf_connected = true;
        dev.audio.playback_eq_index = 3;
        let woke = restarted_ctrl
            .sync(&mut dev, &mut cfg, &info, &dir, false, None)
            .unwrap();
        assert_eq!(woke.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![1]);
        assert_eq!(dev.slots[0].gains_db(), sleep_gains);
        assert_eq!(dev.slots[1].gains_db(), CURVE_B);
        assert_eq!(dev.slots[2].gains_db(), CURVE_C);
        assert_eq!(cfg.onboard_slot, 3);
        assert_eq!(cfg.gains_db, CURVE_C);

        // Pending write for slot 2 followed immediately by physical wheel switch to slot 1 (activate = false):
        // Writes ONLY slot 2, leaves slot 1 active without oscillating!
        dev.audio.playback_eq_index = 1;
        let pending_two = [0.5, 0.5, 0.5, 0.0, 0.0, 0.0, -0.5, -0.5, -0.5, -0.5];
        let flushed = restarted_ctrl
            .write_slot(
                &mut dev,
                &mut cfg,
                &info,
                &dir,
                PendingSlotWrite {
                    slot: 2,
                    name: "Late Two".to_owned(),
                    gains_db: pending_two,
                    force: false,
                },
                false,
            )
            .unwrap();
        assert_eq!(flushed.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![1, 2]);
        assert_eq!(dev.slots[1].gains_db(), pending_two);
        assert_eq!(dev.slots[0].gains_db(), sleep_gains);
        assert_eq!(dev.audio.playback_eq_index, 1);
        assert_eq!(cfg.onboard_slot, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bypass_preserves_stored_curves_never_leaks_flat_and_failed_readback_errors() {
        let dir = temp_backup_dir("bypass-and-verify");
        let mut dev = FakeHeadset::with_three_curves("UNIT-BYP", CURVE_A, CURVE_B, CURVE_C, 1);
        let mut cfg = Config {
            prevent_clipping: false,
            ..Config::default()
        };
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let info = dev.info.clone();

        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();

        // Bypass on slot 1: writes flat ONLY to slot 1, preserves CURVE_A in config, never touches 2 & 3.
        cfg.enabled = false;
        let byp = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(byp.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![1]);
        assert_eq!(dev.slots[0].gains_db(), [0.0; 10]);
        assert_eq!(dev.slots[1].gains_db(), CURVE_B);
        assert_eq!(dev.slots[2].gains_db(), CURVE_C);
        assert_eq!(cfg.slot_desired_gains(1), Some(CURVE_A));
        assert_eq!(byp.profiles.slots[0].status, SlotSyncStatus::Bypassed);

        // Switching to slot 2 (physical wheel) restores CURVE_A to slot 1, exits bypass, and
        // leaves slot 2's CURVE_B completely untouched (no flat leak!).
        dev.audio.playback_eq_index = 2;
        let switched = ctrl
            .handle_physical_slot_change(&mut dev, &mut cfg, &info, &dir)
            .unwrap();
        assert_eq!(switched.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![1, 1]); // restored slot 1 ONLY; slot 2 never written!
        assert_eq!(dev.slots[0].gains_db(), CURVE_A);
        assert_eq!(dev.slots[1].gains_db(), CURVE_B);
        assert_eq!(dev.slots[2].gains_db(), CURVE_C);
        assert!(cfg.enabled);
        assert_eq!(cfg.onboard_slot, 2);

        // Failed verification on write reports VerificationFailed and leaves slot state uncorrupted.
        dev.fail_eq_write_readback = true;
        let err = ctrl
            .write_slot(
                &mut dev,
                &mut cfg,
                &info,
                &dir,
                PendingSlotWrite {
                    slot: 3,
                    name: "Bad Write".to_owned(),
                    gains_db: [5.0; 10],
                    force: false,
                },
                false,
            )
            .unwrap_err();
        assert!(matches!(err, EngineError::VerificationFailed(_)));
        assert_eq!(dev.slots[2].gains_db(), CURVE_C);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wire_slot_validation_rejects_bad_gain_bytes() {
        let mut slot = OnboardEqSlot {
            profile_mask: 0x0001,
            eq_type: EQ_TYPE_PLAYBACK,
            eq_index: 1,
            bands: std::array::from_fn(|i| WireEqBand {
                gain_byte0: 0,
                gain_byte1: 0,
                frequency_hz: ONBOARD_EQ_FREQUENCIES[i],
                filter_type: FILTER_TYPE_BIQUAD,
            }),
        };
        assert!(slot.validate_playback(1).is_ok());
        slot.bands[4].gain_byte0 = 9; // +9.0 dB exceeds ±8.0 dB limit
        assert!(slot.validate_playback(1).is_err());
        slot.bands[4].gain_byte0 = 8;
        slot.bands[4].gain_byte1 = 1; // +8.1 dB exceeds ±8.0 dB limit
        assert!(slot.validate_playback(1).is_err());
    }

    #[test]
    fn firmware_guard_rejects_old_mcu_before_any_slot_read_or_write() {
        let dir = temp_backup_dir("fw-guard");
        let mut dev = FakeHeadset::with_three_curves("UNIT-OLD-FW", CURVE_A, CURVE_B, CURVE_C, 1);
        dev.info.mcu_fw = MIN_HW_EQ_MCU_FW - 1;
        let info = dev.info.clone();
        let mut cfg = Config::default();
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);

        let err = ctrl
            .sync(&mut dev, &mut cfg, &info, &dir, false, None)
            .unwrap_err();
        assert!(matches!(err, EngineError::UnsupportedFirmware { .. }));
        assert!(dev.eq_writes.is_empty());
        assert!(dev.audio_writes.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    // ---- WP-C: Flash-write throttle ----

    #[test]
    fn eq_off_and_on_inside_the_settle_window_writes_nothing_and_the_final_state_wins() {
        let dir = temp_backup_dir("toggle-settle");
        let mut dev = FakeHeadset::with_three_curves("UNIT-TOGGLE", CURVE_A, CURVE_B, CURVE_C, 1);
        // Raw curves: this test checks write timing, not the headroom shift.
        let mut cfg = Config { prevent_clipping: false, ..Config::default() };
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        ctrl.toggle_settle = Duration::from_millis(80);
        let info = dev.info.clone();
        let settle = || std::thread::sleep(Duration::from_millis(120));

        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(ctrl.write_hold_deadline(), None);

        // Off, then on again inside the window: nothing is written, before or after it ends.
        cfg.enabled = false;
        let off = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(off.bands_written, 0);
        assert!(ctrl.write_hold_deadline().is_some());
        cfg.enabled = true;
        let on = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(on.bands_written, 0);
        settle();
        let settled = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(settled.bands_written, 0);
        assert_eq!(ctrl.write_hold_deadline(), None);
        assert!(dev.eq_writes.is_empty());
        assert_eq!(dev.slots[0].gains_db(), CURVE_A);
        assert_eq!(ctrl.flash_writes, 0);

        // Off on its own is written once the window has passed: one flat write, active slot only.
        cfg.enabled = false;
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(dev.eq_writes.is_empty());
        settle();
        let bypassed = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(bypassed.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![1]);
        assert_eq!(dev.slots[0].gains_db(), [0.0; 10]);
        assert_eq!(bypassed.profiles.slots[0].status, SlotSyncStatus::Bypassed);
        assert_eq!(ctrl.flash_writes, 1);

        // On and off again while bypassed leaves the flat slot alone.
        cfg.enabled = true;
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        cfg.enabled = false;
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        settle();
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(dev.eq_writes, vec![1]);
        assert_eq!(ctrl.flash_writes, 1);

        // On: the stored curve comes back with one write once the window has passed.
        cfg.enabled = true;
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(dev.eq_writes, vec![1]);
        settle();
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(dev.eq_writes, vec![1, 1]);
        assert_eq!(dev.slots[0].gains_db(), CURVE_A);
        assert_eq!(ctrl.flash_writes, 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_daemon_waits_750_ms_for_eq_toggles_and_flushes_a_waiting_one_before_quitting() {
        assert_eq!(WRITE_SETTLE, Duration::from_millis(750));
        assert_eq!(ProfileSyncController::new().toggle_settle, WRITE_SETTLE);

        let dir = temp_backup_dir("toggle-flush");
        let mut dev = FakeHeadset::with_three_curves("UNIT-FLUSH", CURVE_A, CURVE_B, CURVE_C, 1);
        let mut cfg = Config::default();
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        ctrl.toggle_settle = WRITE_SETTLE;
        let info = dev.info.clone();

        // Nothing waits, so quitting writes nothing.
        assert!(
            ctrl.flush_pending(&mut dev, &mut cfg, &info, &dir)
                .unwrap()
                .is_none()
        );
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();

        cfg.enabled = false;
        let before = Instant::now();
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        let deadline = ctrl.write_hold_deadline().unwrap();
        assert!(deadline >= before + WRITE_SETTLE);
        assert!(deadline <= Instant::now() + WRITE_SETTLE);
        assert!(dev.eq_writes.is_empty());

        let flushed = ctrl
            .flush_pending(&mut dev, &mut cfg, &info, &dir)
            .unwrap()
            .unwrap();
        assert_eq!(flushed.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![1]);
        assert_eq!(dev.slots[0].gains_db(), [0.0; 10]);
        assert_eq!(ctrl.write_hold_deadline(), None);
        assert_eq!(ctrl.flash_writes, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn queued_writes_to_one_slot_coalesce_and_the_counter_counts_only_real_writes() {
        let dir = temp_backup_dir("coalesce-count");
        let mut dev = FakeHeadset::with_three_curves("UNIT-COUNT", CURVE_A, CURVE_B, CURVE_C, 1);
        // Raw curves: this test checks write timing, not the headroom shift.
        let mut cfg = Config { prevent_clipping: false, ..Config::default() };
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let info = dev.info.clone();

        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(ctrl.flash_writes, 0);

        // Five edits to slot 2 arrive before the daemon writes: one write of the latest curve.
        let mut latest = CURVE_B;
        for step in 1..=5 {
            latest = CURVE_B.map(|g| g + step as f32 * 0.5);
            ctrl.queue_slot_write(PendingSlotWrite {
                slot: 2,
                name: "Tuned".to_owned(),
                gains_db: latest,
                force: false,
            });
        }
        let out = ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(out.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![2]);
        assert_eq!(dev.slots[1].gains_db(), latest);
        assert_eq!(cfg.slot_desired_gains(2), Some(latest));
        assert_eq!(ctrl.flash_writes, 1);

        // The same curve again needs no write, so the counter stays.
        ctrl.queue_slot_write(PendingSlotWrite {
            slot: 2,
            name: "Tuned".to_owned(),
            gains_db: latest,
            force: false,
        });
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(dev.eq_writes, vec![2]);
        assert_eq!(ctrl.flash_writes, 1);

        // A forced re-apply rewrites the active slot: a real write, counted.
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, true, None).unwrap();
        assert_eq!(dev.eq_writes, vec![2, 1]);
        assert_eq!(ctrl.flash_writes, 2);

        // Restoring the backup rewrites only slot 2; slots 1 and 3 still match it.
        let restored = ctrl.restore_backup(&mut dev, &mut cfg, &info, &dir).unwrap();
        assert_eq!(restored.written_slots, vec![2]);
        assert_eq!(dev.eq_writes, vec![2, 1, 2]);
        assert_eq!(ctrl.flash_writes, 3);

        let _ = fs::remove_dir_all(&dir);
    }

    // ---- WP-A: EQ headroom and presets ----

    fn write(slot: u8, gains_db: [f32; 10]) -> PendingSlotWrite {
        PendingSlotWrite {
            slot,
            name: format!("Curve {slot}"),
            gains_db,
            force: false,
        }
    }

    #[test]
    fn prevent_clipping_writes_the_lowered_curve_once_and_keeps_the_users_shape() {
        use crate::config::with_headroom;
        let dir = temp_backup_dir("headroom");
        let mut dev = FakeHeadset::with_three_curves("UNIT-HEAD", CURVE_A, CURVE_B, CURVE_C, 1);
        let mut cfg = Config::default();
        assert!(cfg.prevent_clipping);
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let info = dev.info.clone();

        // Connecting never writes, even though the adopted curves peak above 0 dB.
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        let mut restarted = ProfileSyncController::with_poll_delay(Duration::ZERO);
        restarted.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(dev.eq_writes.is_empty());

        // Writing slot 1 puts the lowered bytes on the headset; config keeps the user's curve.
        let out = ctrl
            .write_slot(&mut dev, &mut cfg, &info, &dir, write(1, CURVE_A), false)
            .unwrap();
        assert_eq!(out.bands_written, 1);
        assert_eq!(dev.eq_writes, vec![1]);
        let lowered = with_headroom(&CURVE_A);
        assert_eq!(dev.slots[0].gains_db(), lowered);
        assert_eq!(lowered[0], 0.0);
        assert_eq!(cfg.slot_desired_gains(1), Some(CURVE_A));
        assert_eq!(cfg.gains_db, CURVE_A);
        assert_eq!(out.profiles.slots[0].hardware_gains_db, Some(lowered));

        // A slot that already holds the lowered curve is not written again.
        let again = ctrl
            .write_slot(&mut dev, &mut cfg, &info, &dir, write(1, CURVE_A), false)
            .unwrap();
        assert_eq!(again.bands_written, 0);
        assert_eq!(dev.eq_writes, vec![1]);

        // EQ off writes flat; EQ on restores the lowered curve, not the raw one.
        cfg.enabled = false;
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(dev.slots[0].gains_db(), [0.0; 10]);
        cfg.enabled = true;
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert_eq!(dev.eq_writes, vec![1, 1, 1]);
        assert_eq!(dev.slots[0].gains_db(), lowered);

        // Re-apply (force) also writes the lowered curve.
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, true, None).unwrap();
        assert_eq!(dev.slots[0].gains_db(), lowered);

        // A curve that never goes above 0 dB is written exactly as drawn.
        let quiet = [-3.0, -2.0, -1.0, 0.0, -0.5, -1.5, -2.5, -3.5, -6.0, -8.0];
        ctrl.write_slot(&mut dev, &mut cfg, &info, &dir, write(3, quiet), false)
            .unwrap();
        assert_eq!(dev.slots[2].gains_db(), quiet);

        // With Prevent clipping off nothing changes: the raw curve is written.
        cfg.prevent_clipping = false;
        let writes = dev.eq_writes.len();
        ctrl.write_slot(&mut dev, &mut cfg, &info, &dir, write(2, CURVE_C), false)
            .unwrap();
        assert_eq!(dev.eq_writes.len(), writes + 1);
        assert_eq!(dev.slots[1].gains_db(), CURVE_C);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_apply_writes_the_lowered_curve_and_skips_a_slot_that_already_holds_it() {
        use crate::config::with_headroom;
        use crate::engine::apply_preset_with_backup_dir;
        let dir = temp_backup_dir("headroom-apply");
        let mut dev = FakeHeadset::with_three_curves("UNIT-APPLY", CURVE_A, CURVE_B, CURVE_C, 1);
        let info = dev.info.clone();
        let mut cfg = Config::default();
        cfg.set_slot_curve(1, "Mine", CURVE_A);

        let first = apply_preset_with_backup_dir(&mut dev, &cfg, false, info.clone(), &dir).unwrap();
        assert!(first.bands_written);
        assert_eq!(dev.eq_writes, vec![1]);
        assert_eq!(dev.slots[0].gains_db(), with_headroom(&CURVE_A));

        let second = apply_preset_with_backup_dir(&mut dev, &cfg, false, info, &dir).unwrap();
        assert!(!second.bands_written);
        assert_eq!(dev.eq_writes, vec![1]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_active_profile_set_in_toml_still_pins_the_slot() {
        let dir = temp_backup_dir("lock-toml");
        let mut dev = FakeHeadset::with_three_curves("UNIT-LOCK", CURVE_A, CURVE_B, CURVE_C, 2);
        let mut cfg = Config::from_toml_str(
            r#"
            preset_name = "Pinned"
            onboard_slot = 2
            lock_active_profile = true
            gains_db = [-2.5, -2.0, -1.5, -0.5, 0.5, 1.5, 3.0, 4.5, 3.0, 1.0]
            "#,
        )
        .unwrap();
        assert!(cfg.lock_active_profile);
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        let info = dev.info.clone();
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();

        // Turning the station wheel to slot 3 is reversed, with no flash write.
        dev.audio.playback_eq_index = 3;
        let out = ctrl
            .handle_physical_slot_change(&mut dev, &mut cfg, &info, &dir)
            .unwrap();
        assert!(out.slot_switched);
        assert_eq!(dev.audio.playback_eq_index, 2);
        assert_eq!(cfg.onboard_slot, 2);
        assert!(dev.eq_writes.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    // ---- Review wave 1: upgrading from 1.1.0 ----

    #[test]
    fn configs_written_by_1_1_0_cause_no_writes_on_startup_and_edits_stay_as_drawn() {
        const BASS_SLAM: [f32; 10] = [8.0, 6.5, 3.5, 0.5, 0.5, 1.2, 2.6, 4.8, 5.4, 7.0];
        const BALANCED: [f32; 10] = [2.8, 2.2, 0.5, -1.2, -0.4, 0.2, 1.4, 2.2, 1.0, -0.5];
        let dir = temp_backup_dir("v110-upgrade");

        // The headset holds what 1.1.0 wrote for this config: its stored curves, not lowered.
        let mut dev = FakeHeadset::with_three_curves("UNIT-V110", BASS_SLAM, BALANCED, CURVE_C, 2);
        let mut cfg =
            Config::from_toml_str(include_str!("testdata/config-1.1.0-customized.toml")).unwrap();
        let info = dev.info.clone();
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);

        // Starting the new version and reconnecting write nothing.
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        ctrl.reset_connection(false);
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(dev.eq_writes.is_empty());
        assert_eq!(cfg.slot_name(3), "Movies");
        assert_eq!(cfg.slot_desired_gains(3), Some(CURVE_C));

        // Prevent clipping stays off, so an edit writes the curve exactly as drawn.
        let mut edited = BASS_SLAM;
        edited[9] = 6.5;
        ctrl.write_slot(
            &mut dev,
            &mut cfg,
            &info,
            &dir,
            PendingSlotWrite {
                slot: 1,
                name: "Alpha 2 Bass Slam".to_owned(),
                gains_db: edited,
                force: false,
            },
            false,
        )
        .unwrap();
        assert_eq!(dev.eq_writes, vec![1]);
        assert_eq!(dev.slots[0].gains_db(), edited);

        // A first-run 1.1.0 config adopts boosted headset curves without writing or lowering them.
        let mut dev = FakeHeadset::with_three_curves("UNIT-V110-NEW", CURVE_A, CURVE_B, CURVE_C, 1);
        let mut cfg =
            Config::from_toml_str(include_str!("testdata/config-1.1.0-fresh.toml")).unwrap();
        let info = dev.info.clone();
        let mut ctrl = ProfileSyncController::with_poll_delay(Duration::ZERO);
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        ctrl.sync(&mut dev, &mut cfg, &info, &dir, false, None).unwrap();
        assert!(dev.eq_writes.is_empty());
        assert!(!cfg.prevent_clipping);
        assert_eq!(cfg.slot_desired_gains(1), Some(CURVE_A));
        assert_eq!(cfg.gains_db, CURVE_A);

        let _ = fs::remove_dir_all(&dir);
    }
}

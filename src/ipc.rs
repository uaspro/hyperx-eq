//! Zero-overhead local Windows Named Pipe IPC between the background tray daemon (sole HID owner)
//! and the on-demand GPU UI window (`hyperx-eq --ui`).

use crate::buttons::ButtonBackupInfo;
use crate::config::Config;
use crate::engine::AudioChange;
use crate::protocol::{
    BatteryInfo, GENERAL_KEY_RECORD_LEN, MicrophoneSettings, ONBOARD_EQ_SLOT_COUNT,
    PromptSoundMode,
};
use crate::shortcuts::ShortcutsRuntimeState;
use crate::startup::to_wide;
use serde::{Deserialize, Serialize};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    ReadFile, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT, WaitNamedPipeW,
};

pub const PIPE_NAME: &str = r"\\.\pipe\HyperXEQ_IPC_v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionState {
    Active,
    Bypassed,
    HeadsetSleeping,
    Reconnecting,
    /// The station is plugged in but has stopped answering; a restart or replug fixes it.
    NotResponding,
    Disconnected,
    Error,
}

impl ConnectionState {
    pub fn audio_is_live(self) -> bool {
        matches!(self, Self::Active | Self::Bypassed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonState {
    pub connection: ConnectionState,
    pub serial: Option<String>,
    pub mcu_fw: Option<u16>,
    pub headset_fw: Option<u16>,
    pub battery: Option<BatteryInfoDto>,
    pub playback_volume: Option<u8>,
    pub playback_muted: Option<bool>,
    pub chat_mix_level: Option<u8>,
    /// Absent with an older daemon, a sleeping headset or an unconfirmed audio report.
    #[serde(default)]
    pub microphone: Option<MicrophoneState>,
    pub prompt_mode: Option<PromptSoundMode>,
    pub led_brightness: Option<u8>,
    pub startup_enabled: bool,
    pub config: Config,
    pub syncing: bool,
    pub last_message: String,
    #[serde(default)]
    pub last_sync_unix_seconds: Option<u64>,
    /// Advances only when a device-info query receives its matching response.
    #[serde(default)]
    pub station_reads: u64,
    /// Multi-slot onboard hardware EQ state, backup info, and confirmed active slot cue for HX-04.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboard_profiles: Option<OnboardProfilesState>,
    /// Live PC global shortcut registration state (absent with an older daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcuts: Option<ShortcutsRuntimeState>,
    /// Confirmed onboard station button table (`K1`–`K6`) and per-device backup info.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station_buttons: Option<StationButtonsState>,
}

/// Confirmed hardware button assignments read from the Cloud Alpha 2 Wireless base station.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationButtonsState {
    pub supported: bool,
    #[serde(default)]
    pub records: Vec<[u8; GENERAL_KEY_RECORD_LEN]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<ButtonBackupInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlotSyncStatus {
    /// Slot has not been read from the headset yet (or headset is disconnected/unknown).
    Unknown,
    /// Slot was read and validated from the headset and matches desired/observed hardware state.
    Synced,
    /// Local edits or preset assignment are waiting to be written to this slot.
    Pending,
    /// Temporary flat EQ bypass is active on this slot while its stored curve is preserved.
    Bypassed,
    /// Slot read or validation failed (invalid type, index, band count, frequencies, or unreadable).
    Invalid,
    /// Slot index exceeds the number of onboard playback EQ slots reported by the headset.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareSlotState {
    pub index: u8,
    pub status: SlotSyncStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_gains_db: Option<[f32; 10]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HardwareSlotState {
    pub fn unknown(index: u8) -> Self {
        Self {
            index,
            status: SlotSyncStatus::Unknown,
            hardware_gains_db: None,
            error: None,
        }
    }
}

/// Confirmed active onboard profile slot and its chosen indicator color.
/// Published on `DaemonState` so HX-04 can trigger a brief ring cue only on confirmed changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveProfileCue {
    pub slot: u8,
    pub color: [u8; 3],
    pub change_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardBackupInfo {
    /// Non-reversible device fingerprint prefix (never the raw serial number).
    pub device_tag: String,
    pub captured_unix_seconds: u64,
    pub active_slot: u8,
    pub slot_count: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnboardProfilesState {
    pub supported_slots: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_active_slot: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_cue: Option<ActiveProfileCue>,
    pub slots: [HardwareSlotState; ONBOARD_EQ_SLOT_COUNT],
    pub ready_to_write: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<OnboardBackupInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_block_reason: Option<String>,
}

impl OnboardProfilesState {
    pub fn unknown() -> Self {
        Self {
            supported_slots: ONBOARD_EQ_SLOT_COUNT as u8,
            confirmed_active_slot: None,
            active_cue: None,
            slots: [
                HardwareSlotState::unknown(1),
                HardwareSlotState::unknown(2),
                HardwareSlotState::unknown(3),
            ],
            ready_to_write: false,
            backup: None,
            write_block_reason: None,
        }
    }
}

impl DaemonState {
    pub fn live_microphone(&self) -> Option<MicrophoneState> {
        self.microphone.filter(|_| self.connection.audio_is_live())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrophoneState {
    /// Changes when the daemon loses the live microphone state.
    pub session: u64,
    pub muted: bool,
    pub settings: MicrophoneSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatteryInfoDto {
    pub charging: bool,
    pub percent: u8,
}

impl From<BatteryInfo> for BatteryInfoDto {
    fn from(b: BatteryInfo) -> Self {
        Self {
            charging: b.charging,
            percent: b.percent,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcRequest {
    GetState,
    UpdateConfig { config: Box<Config>, force: bool },
    /// Hardware playback level in percent. The headset stores it, so it is not part of `Config`.
    SetPlaybackVolume { percent: u8 },
    SetAudio {
        change: AudioChange,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        microphone_session: Option<u64>,
    },
    /// Select an active onboard playback EQ slot (`1..=3`) without rewriting flash bands.
    SelectSlot { slot: u8 },
    /// Write bands to a specific onboard playback EQ slot (`1..=3`) without touching the others.
    WriteSlot {
        slot: u8,
        name: String,
        gains_db: [f32; 10],
        #[serde(default = "default_true_ipc")]
        activate: bool,
        #[serde(default)]
        force: bool,
    },
    /// Deliberately restore the per-device pre-overwrite onboard EQ backup.
    RestoreOnboardBackup,
    /// Re-read all supported onboard slots from hardware without writing anything.
    RefreshProfiles,
    /// Briefly display the current confirmed headset battery charge on the base station ring.
    ShowBatteryCue,
    /// Play one status cue on the base station for 2 seconds, even if it is switched off.
    PreviewCue { cue: crate::indicators::CueEvent },
    /// Write the full station button assignment table (`0x20 0x01`/`0x20 0x02`) with backup + readback.
    WriteStationButtons {
        records: Vec<[u8; GENERAL_KEY_RECORD_LEN]>,
    },
    /// Restore a single station key (`1..=6`) from per-device backup or factory defaults.
    RestoreStationKey { key: u8, factory: bool },
    /// Restore all six station keys from per-device backup or factory defaults (never global MCU reset).
    RestoreAllStationKeys { factory: bool },
    /// Re-read the confirmed station button table from hardware without writing anything.
    RefreshStationButtons,
    /// Close (`true`) or reopen the station so Windows can restart it.
    PauseStation { paused: bool },
    SetStartup { enabled: bool },
    ImportNgenuity { preset_name: String },
    ShowUi,
    QuitDaemon,
}

fn default_true_ipc() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    State(Box<DaemonState>),
    Ok(String),
    Error(String),
}

/// Send a single synchronous JSON-line request to the running tray daemon.
pub fn send_request(req: &IpcRequest, timeout_ms: u32) -> Result<IpcResponse, String> {
    send_request_to(PIPE_NAME, req, timeout_ms)
}

fn send_request_to(name: &str, req: &IpcRequest, timeout_ms: u32) -> Result<IpcResponse, String> {
    let pipe_w = to_wide(name);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    let handle = loop {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
        // Zero would mean the server's default wait instead of "do not wait".
        unsafe { WaitNamedPipeW(pipe_w.as_ptr(), left.max(1)) };
        let handle = unsafe {
            CreateFileW(
                pipe_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            break handle;
        }
        let err = unsafe { GetLastError() };
        // Another client took the free instance between the wait and the open.
        if err != ERROR_PIPE_BUSY || left == 0 {
            return Err(format!(
                "Cannot connect to HyperX EQ daemon (Win32 error {err})"
            ));
        }
    };

    let res = (|| {
        let mut payload =
            serde_json::to_vec(req).map_err(|e| format!("IPC serialize error: {e}"))?;
        payload.push(b'\n');
        write_all(handle, &payload)?;
        let line = read_line(handle)?;
        serde_json::from_slice::<IpcResponse>(&line)
            .map_err(|e| format!("IPC deserialize error: {e}"))
    })();

    unsafe { CloseHandle(handle) };
    res
}

/// Blocking named pipe server loop (run on a dedicated background thread inside the tray daemon).
pub fn serve_pipe<F>(stop_flag: std::sync::Arc<std::sync::atomic::AtomicBool>, handler: F)
where
    F: Fn(IpcRequest) -> IpcResponse,
{
    serve_pipe_at(PIPE_NAME, stop_flag, handler);
}

fn serve_pipe_at<F>(
    name: &str,
    stop_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handler: F,
) where
    F: Fn(IpcRequest) -> IpcResponse,
{
    let pipe_w = to_wide(name);
    let mut listening = create_pipe_instance(&pipe_w);
    while !stop_flag.load(std::sync::atomic::Ordering::Acquire) {
        let Some(handle) = listening.take() else {
            std::thread::sleep(Duration::from_millis(250));
            listening = create_pipe_instance(&pipe_w);
            continue;
        };

        let connected = unsafe { ConnectNamedPipe(handle, null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;

        // The next instance must exist before this one closes. Otherwise the pipe disappears for a
        // moment and a request sent right after a reply fails as if the daemon were not running.
        listening = create_pipe_instance(&pipe_w);

        if connected
            && !stop_flag.load(std::sync::atomic::Ordering::Acquire)
            && let Ok(line) = read_line(handle)
        {
            let resp = match serde_json::from_slice::<IpcRequest>(&line) {
                Ok(req) => handler(req),
                Err(e) => IpcResponse::Error(format!("Invalid IPC request: {e}")),
            };
            if let Ok(mut out) = serde_json::to_vec(&resp) {
                out.push(b'\n');
                let _ = write_all(handle, &out);
                unsafe { FlushFileBuffers(handle) };
            }
        }

        unsafe {
            DisconnectNamedPipe(handle);
            CloseHandle(handle);
        }
    }
    if let Some(handle) = listening {
        unsafe { CloseHandle(handle) };
    }
}

fn create_pipe_instance(pipe_w: &[u16]) -> Option<HANDLE> {
    let handle = unsafe {
        CreateNamedPipeW(
            pipe_w.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            4,
            16 * 1024,
            16 * 1024,
            0,
            null(),
        )
    };
    (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(handle)
}

/// Connect briefly to unblock a waiting `ConnectNamedPipe` during daemon shutdown.
pub fn wake_pipe_for_shutdown() {
    wake_pipe_at(PIPE_NAME);
}

fn wake_pipe_at(name: &str) {
    let pipe_w = to_wide(name);
    let h = unsafe {
        CreateFileW(
            pipe_w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if !h.is_null() && h != INVALID_HANDLE_VALUE {
        unsafe { CloseHandle(h) };
    }
}

fn write_all(handle: HANDLE, data: &[u8]) -> Result<(), String> {
    let mut off = 0usize;
    while off < data.len() {
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                handle,
                data[off..].as_ptr(),
                (data.len() - off) as u32,
                &mut written,
                null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            return Err(format!("Pipe WriteFile failed (err {})", unsafe {
                GetLastError()
            }));
        }
        off += written as usize;
    }
    Ok(())
}

fn read_line(handle: HANDLE) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        let mut n: u32 = 0;
        let ok = unsafe {
            ReadFile(
                handle,
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                &mut n,
                null_mut(),
            )
        };
        if ok == 0 || n == 0 {
            if out.is_empty() {
                return Err(format!("Pipe ReadFile failed (err {})", unsafe {
                    GetLastError()
                }));
            }
            break;
        }
        let slice = &chunk[..n as usize];
        if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&slice[..pos]);
            break;
        }
        out.extend_from_slice(slice);
        if out.len() > 64 * 1024 {
            return Err("IPC message too large".to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn existing_set_audio_requests_still_use_the_legacy_shape() {
        let json = r#"{"SetAudio":{"change":{"PlaybackMute":{"muted":true}}}}"#;
        let request = serde_json::from_str::<IpcRequest>(json).unwrap();
        assert!(matches!(
            request,
            IpcRequest::SetAudio {
                change: AudioChange::PlaybackMute { muted: true },
                microphone_session: None,
            }
        ));
        assert_eq!(serde_json::to_string(&request).unwrap(), json);
    }

    #[test]
    fn back_to_back_and_parallel_requests_always_reach_the_daemon() {
        let name = format!(r"\\.\pipe\HyperXEQ_test_{}", std::process::id());
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let (name, stop) = (name.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                serve_pipe_at(&name, stop, |_| IpcResponse::Ok("done".to_owned()));
            })
        };
        let ask = |name: &str| send_request_to(name, &IpcRequest::GetState, 2000);
        while ask(&name).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }

        let clients: Vec<_> = (0..3)
            .map(|_| {
                let name = name.clone();
                std::thread::spawn(move || {
                    (0..300)
                        .filter_map(|_| send_request_to(&name, &IpcRequest::GetState, 2000).err())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for client in clients {
            assert_eq!(client.join().unwrap(), Vec::<String>::new());
        }

        stop.store(true, Ordering::Release);
        wake_pipe_at(&name);
        server.join().unwrap();
        assert!(ask(&name).is_err());
    }
}

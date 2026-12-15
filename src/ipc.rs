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
use crate::log_warn;
use serde::{Deserialize, Serialize};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

pub const PIPE_NAME: &str = r"\\.\pipe\HyperXEQ_IPC_v1";
/// How long a connected client may take to send its request, and again to take its reply.
/// A client that stalls is dropped, so it cannot hold up the clients behind it.
const CLIENT_IO_LIMIT: Duration = Duration::from_secs(2);
/// Clients let the daemon identify them, never act as them.
const CLIENT_FLAGS: u32 = SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;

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
    /// Estimated minutes until the battery is empty, once the discharge rate is known (absent
    /// while charging, before 30 minutes and a 3 % drop, and with an older daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_minutes_left: Option<u32>,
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

pub(crate) fn send_request_to(
    name: &str,
    req: &IpcRequest,
    timeout_ms: u32,
) -> Result<IpcResponse, String> {
    let handle = connect_to(name, timeout_ms)?;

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

/// Open the client end of the pipe, waiting up to `timeout_ms` for a free instance.
fn connect_to(name: &str, timeout_ms: u32) -> Result<HANDLE, String> {
    let pipe_w = to_wide(name);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    loop {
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
                CLIENT_FLAGS,
                null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            return Ok(handle);
        }
        let err = unsafe { GetLastError() };
        // Another client took the free instance between the wait and the open.
        if err != ERROR_PIPE_BUSY || left == 0 {
            return Err(format!(
                "Cannot connect to HyperX EQ daemon (Win32 error {err})"
            ));
        }
    }
}

/// Blocking named pipe server loop (run on a dedicated background thread inside the tray daemon).
pub fn serve_pipe<F>(stop_flag: std::sync::Arc<std::sync::atomic::AtomicBool>, handler: F)
where
    F: Fn(IpcRequest) -> IpcResponse,
{
    serve_pipe_at(PIPE_NAME, stop_flag, handler);
}

pub(crate) fn serve_pipe_at<F>(
    name: &str,
    stop_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handler: F,
) where
    F: Fn(IpcRequest) -> IpcResponse,
{
    serve_pipe_within(name, stop_flag, CLIENT_IO_LIMIT, handler);
}

fn serve_pipe_within<F>(
    name: &str,
    stop_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    io_limit: Duration,
    handler: F,
) where
    F: Fn(IpcRequest) -> IpcResponse,
{
    let pipe_w = to_wide(name);
    // One manual-reset event serves every overlapped operation of this thread.
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        log_warn!("IPC server could not start (CreateEventW error {})", unsafe {
            GetLastError()
        });
        return;
    }
    // The first instance claims the name. If another process created it first, keep retrying
    // instead of serving clients on a pipe the daemon does not own.
    let mut listening = create_pipe_instance(&pipe_w, true);
    let mut claimed = listening.is_some();
    if !claimed {
        log_warn!("IPC pipe is not available (Win32 error {}); retrying", unsafe {
            GetLastError()
        });
    }
    while !stop_flag.load(std::sync::atomic::Ordering::Acquire) {
        let Some(handle) = listening.take() else {
            std::thread::sleep(Duration::from_millis(250));
            listening = create_pipe_instance(&pipe_w, !claimed);
            claimed |= listening.is_some();
            continue;
        };

        let connected = wait_for_client(handle, event);

        // The next instance must exist before this one closes. Otherwise the pipe disappears for a
        // moment and a request sent right after a reply fails as if the daemon were not running.
        listening = create_pipe_instance(&pipe_w, false);

        if connected && !stop_flag.load(std::sync::atomic::Ordering::Acquire) {
            serve_client(handle, event, io_limit, &handler);
        }

        unsafe {
            DisconnectNamedPipe(handle);
            CloseHandle(handle);
        }
    }
    if let Some(handle) = listening {
        unsafe { CloseHandle(handle) };
    }
    unsafe { CloseHandle(event) };
}

/// Read one request, answer it, and let the client take the reply. Each step gets `io_limit`.
fn serve_client<F>(handle: HANDLE, event: HANDLE, io_limit: Duration, handler: &F)
where
    F: Fn(IpcRequest) -> IpcResponse,
{
    let deadline = Instant::now() + io_limit;
    let Ok(line) = read_line_with(|buf| overlapped_read(handle, event, buf, deadline)) else {
        return;
    };
    let resp = match serde_json::from_slice::<IpcRequest>(&line) {
        Ok(req) => handler(req),
        Err(e) => IpcResponse::Error(format!("Invalid IPC request: {e}")),
    };
    let Ok(mut out) = serde_json::to_vec(&resp) else {
        return;
    };
    out.push(b'\n');
    let deadline = Instant::now() + io_limit;
    if write_all_with(&out, |buf| overlapped_write(handle, event, buf, deadline)).is_ok() {
        // Disconnecting discards a reply the client has not read yet, so wait until it hangs up.
        // FlushFileBuffers would do the same without a time limit.
        let _ = overlapped_read(handle, event, &mut [0u8; 1], deadline);
    }
}

/// `first` claims the name: creation fails if an instance already exists, so no other process can
/// serve the daemon's clients. Later instances must not set it.
fn create_pipe_instance(pipe_w: &[u16], first: bool) -> Option<HANDLE> {
    let claim = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let handle = unsafe {
        CreateNamedPipeW(
            pipe_w.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | claim,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            4,
            16 * 1024,
            16 * 1024,
            0,
            null(),
        )
    };
    (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(handle)
}

/// Wait for a client to connect. The shutdown wake connects too.
fn wait_for_client(handle: HANDLE, event: HANDLE) -> bool {
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = event;
    let ov = &raw mut ov;
    if unsafe { ConnectNamedPipe(handle, ov) } != 0 {
        return true;
    }
    match unsafe { GetLastError() } {
        ERROR_PIPE_CONNECTED => true,
        ERROR_IO_PENDING => {
            let mut n = 0;
            unsafe { GetOverlappedResult(handle, ov, &mut n, 1) != 0 }
        }
        _ => false,
    }
}

fn overlapped_read(
    handle: HANDLE,
    event: HANDLE,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<usize, u32> {
    overlapped_io(handle, event, deadline, |ov| unsafe {
        ReadFile(handle, buf.as_mut_ptr(), buf.len() as u32, null_mut(), ov)
    })
}

fn overlapped_write(
    handle: HANDLE,
    event: HANDLE,
    buf: &[u8],
    deadline: Instant,
) -> Result<usize, u32> {
    overlapped_io(handle, event, deadline, |ov| unsafe {
        WriteFile(handle, buf.as_ptr(), buf.len() as u32, null_mut(), ov)
    })
}

/// Run one overlapped read or write until `deadline`. A late one is cancelled and reported as
/// `WAIT_TIMEOUT`.
fn overlapped_io(
    handle: HANDLE,
    event: HANDLE,
    deadline: Instant,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> Result<usize, u32> {
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = event;
    let ov = &raw mut ov;
    let mut n = 0;
    if start(ov) == 0 {
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(err);
        }
        let left = deadline.saturating_duration_since(Instant::now()).as_millis();
        // `u32::MAX` would mean INFINITE.
        let left = u32::try_from(left).unwrap_or(u32::MAX - 1);
        if unsafe { WaitForSingleObject(event, left) } != WAIT_OBJECT_0 {
            unsafe {
                CancelIoEx(handle, ov);
                // The kernel owns the buffer and `ov` until the cancelled operation completes.
                GetOverlappedResult(handle, ov, &mut n, 1);
            }
            return Err(WAIT_TIMEOUT);
        }
    }
    if unsafe { GetOverlappedResult(handle, ov, &mut n, 0) } == 0 {
        return Err(unsafe { GetLastError() });
    }
    Ok(n as usize)
}

/// Connect briefly to unblock a waiting `ConnectNamedPipe` during daemon shutdown.
pub fn wake_pipe_for_shutdown() {
    wake_pipe_at(PIPE_NAME);
}

pub(crate) fn wake_pipe_at(name: &str) {
    if let Ok(h) = connect_to(name, 0) {
        unsafe { CloseHandle(h) };
    }
}

fn write_all(handle: HANDLE, data: &[u8]) -> Result<(), String> {
    write_all_with(data, |buf| {
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(handle, buf.as_ptr(), buf.len() as u32, &mut written, null_mut())
        };
        if ok == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(written as usize)
        }
    })
}

fn write_all_with(
    data: &[u8],
    mut write: impl FnMut(&[u8]) -> Result<usize, u32>,
) -> Result<(), String> {
    let mut off = 0usize;
    while off < data.len() {
        match write(&data[off..]) {
            Ok(written) if written > 0 => off += written,
            Ok(_) => return Err("Pipe WriteFile wrote nothing".to_string()),
            Err(code) => return Err(format!("Pipe WriteFile failed (err {code})")),
        }
    }
    Ok(())
}

fn read_line(handle: HANDLE) -> Result<Vec<u8>, String> {
    read_line_with(|buf| {
        let mut n: u32 = 0;
        let ok = unsafe {
            ReadFile(handle, buf.as_mut_ptr(), buf.len() as u32, &mut n, null_mut())
        };
        if ok == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(n as usize)
        }
    })
}

/// Read up to the first newline. Data that arrived before the other end hung up still counts as
/// the line; a timed-out read never does.
fn read_line_with(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, u32>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        let n = match read(&mut chunk) {
            Err(WAIT_TIMEOUT) => return Err("Pipe read timed out".to_string()),
            Ok(0) | Err(_) if !out.is_empty() => break,
            Ok(0) => return Err("Pipe closed before a message arrived".to_string()),
            Err(code) => return Err(format!("Pipe ReadFile failed (err {code})")),
            Ok(n) => n,
        };
        let slice = &chunk[..n];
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

    // ---- WP-D: Hardening and release ----

    use std::sync::atomic::AtomicUsize;
    use std::thread::JoinHandle;
    use windows_sys::Win32::Security::{
        GetTokenInformation, RevertToSelf, SecurityIdentification, TOKEN_QUERY,
        TokenImpersonationLevel,
    };
    use windows_sys::Win32::System::Pipes::{GetNamedPipeHandleStateW, ImpersonateNamedPipeClient};
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    fn test_pipe(tag: &str) -> String {
        format!(r"\\.\pipe\HyperXEQ_test_{tag}_{}", std::process::id())
    }

    /// Start a server on a test pipe and wait until it answers.
    fn start_server(
        tag: &str,
        io_limit: Duration,
        handler: impl Fn(IpcRequest) -> IpcResponse + Send + 'static,
    ) -> (String, Arc<AtomicBool>, JoinHandle<()>) {
        let name = test_pipe(tag);
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let (name, stop) = (name.clone(), Arc::clone(&stop));
            std::thread::spawn(move || serve_pipe_within(&name, stop, io_limit, handler))
        };
        while send_request_to(&name, &IpcRequest::GetState, 2000).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
        (name, stop, server)
    }

    fn stop_server(name: &str, stop: &AtomicBool, server: JoinHandle<()>) {
        stop.store(true, Ordering::Release);
        wake_pipe_at(name);
        server.join().unwrap();
    }

    fn answer_ok(_: IpcRequest) -> IpcResponse {
        IpcResponse::Ok("done".to_owned())
    }

    #[test]
    fn removed_requests_get_an_invalid_request_error() {
        let handled = Arc::new(AtomicUsize::new(0));
        let (name, stop, server) = {
            let handled = Arc::clone(&handled);
            start_server("removed", CLIENT_IO_LIMIT, move |req| {
                handled.fetch_add(1, Ordering::SeqCst);
                answer_ok(req)
            })
        };
        let probes = handled.load(Ordering::SeqCst);

        for line in [
            "\"RefreshProfiles\"\n",
            "\"ShowBatteryCue\"\n",
            "{\"SetPlaybackVolume\":{\"percent\":40}}\n",
        ] {
            // Any local process can send these lines, as an older app version did.
            let handle = connect_to(&name, 2000).unwrap();
            let reply = write_all(handle, line.as_bytes()).and_then(|()| read_line(handle));
            unsafe { CloseHandle(handle) };
            match serde_json::from_slice::<IpcResponse>(&reply.unwrap()) {
                Ok(IpcResponse::Error(msg)) => {
                    assert!(msg.starts_with("Invalid IPC request"), "{line}: {msg}")
                }
                other => panic!("{line}: {other:?}"),
            }
        }

        assert_eq!(handled.load(Ordering::SeqCst), probes, "no removed request reaches the daemon");
        assert!(matches!(
            send_request_to(&name, &IpcRequest::GetState, 2000),
            Ok(IpcResponse::Ok(_))
        ));
        stop_server(&name, &stop, server);
    }

    #[test]
    fn a_stalled_client_does_not_block_the_next_one() {
        let (name, stop, server) = start_server("stalled", Duration::from_millis(200), answer_ok);
        // Connect and send half a request, then keep the pipe open without ever finishing it.
        let stalled = connect_to(&name, 2000).unwrap();
        write_all(stalled, b"\"GetSta").unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let next = {
            let name = name.clone();
            std::thread::spawn(move || {
                let _ = tx.send(send_request_to(&name, &IpcRequest::GetState, 2000));
            })
        };
        let reply = rx.recv_timeout(Duration::from_secs(5));
        // Closing the stalled client also frees a server that waits forever, so the test ends.
        unsafe { CloseHandle(stalled) };
        next.join().unwrap();
        assert!(matches!(reply, Ok(Ok(IpcResponse::Ok(_)))), "{reply:?}");
        stop_server(&name, &stop, server);
    }

    #[test]
    fn a_reply_larger_than_the_pipe_buffer_arrives_whole() {
        // The daemon state can outgrow the 16 KB pipe buffer; the write then waits for the reader.
        let (name, stop, server) = start_server("large", CLIENT_IO_LIMIT, |_| {
            IpcResponse::Ok("x".repeat(40 * 1024))
        });
        for _ in 0..20 {
            match send_request_to(&name, &IpcRequest::GetState, 2000) {
                Ok(IpcResponse::Ok(text)) => assert_eq!(text.len(), 40 * 1024),
                other => panic!("{other:?}"),
            }
        }
        stop_server(&name, &stop, server);
    }

    #[test]
    fn the_server_never_joins_a_pipe_another_process_created() {
        let name = test_pipe("squat");
        let pipe_w = to_wide(&name);
        let squatter = create_pipe_instance(&pipe_w, true).expect("free test pipe name");
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let (name, stop) = (name.clone(), Arc::clone(&stop));
            std::thread::spawn(move || serve_pipe_at(&name, stop, answer_ok))
        };

        // The server retries every 250 ms; none of its tries may add an instance to this pipe.
        std::thread::sleep(Duration::from_millis(600));
        let mut instances = 0;
        let ok = unsafe {
            GetNamedPipeHandleStateW(
                squatter,
                null_mut(),
                &mut instances,
                null_mut(),
                null_mut(),
                null_mut(),
                0,
            )
        };
        assert_ne!(ok, 0);
        assert_eq!(instances, 1);

        // Once the name is free, the server claims it and answers.
        unsafe { CloseHandle(squatter) };
        let deadline = Instant::now() + Duration::from_secs(5);
        let reply = loop {
            let reply = send_request_to(&name, &IpcRequest::GetState, 500);
            if reply.is_ok() || Instant::now() > deadline {
                break reply;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(matches!(reply, Ok(IpcResponse::Ok(_))), "{reply:?}");
        stop_server(&name, &stop, server);
    }

    #[test]
    fn clients_let_the_daemon_identify_them_but_not_act_as_them() {
        let name = test_pipe("sqos");
        let server = create_pipe_instance(&to_wide(&name), true).unwrap();
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        let client = {
            let name = name.clone();
            std::thread::spawn(move || send_request_to(&name, &IpcRequest::GetState, 2000))
        };

        assert!(wait_for_client(server, event));
        let deadline = Instant::now() + Duration::from_secs(2);
        // Impersonation needs a message from the client first.
        read_line_with(|buf| overlapped_read(server, event, buf, deadline)).unwrap();
        let level = client_impersonation_level(server);
        write_all_with(b"{\"Ok\":\"done\"}\n", |buf| {
            overlapped_write(server, event, buf, deadline)
        })
        .unwrap();
        assert!(matches!(client.join().unwrap(), Ok(IpcResponse::Ok(_))));
        unsafe {
            CloseHandle(server);
            CloseHandle(event);
        }

        assert_eq!(level, Some(SecurityIdentification));
    }

    /// The impersonation level the connected client grants this server.
    fn client_impersonation_level(pipe: HANDLE) -> Option<i32> {
        unsafe {
            if ImpersonateNamedPipeClient(pipe) == 0 {
                return None;
            }
            let mut token = null_mut();
            let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token);
            RevertToSelf();
            if opened == 0 {
                return None;
            }
            let mut level = 0i32;
            let mut len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenImpersonationLevel,
                (&raw mut level).cast(),
                size_of::<i32>() as u32,
                &mut len,
            );
            CloseHandle(token);
            (ok != 0).then_some(level)
        }
    }
}

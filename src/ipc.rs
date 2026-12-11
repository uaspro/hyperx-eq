//! Zero-overhead local Windows Named Pipe IPC between the background tray daemon (sole HID owner)
//! and the on-demand GPU UI window (`hyperx-eq --ui`).

use crate::config::Config;
use crate::protocol::{BatteryInfo, PromptSoundMode};
use crate::startup::to_wide;
use serde::{Deserialize, Serialize};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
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
    Disconnected,
    Error,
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
    pub prompt_mode: Option<PromptSoundMode>,
    pub led_brightness: Option<u8>,
    pub startup_enabled: bool,
    pub config: Config,
    pub syncing: bool,
    pub last_message: String,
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
    UpdateConfig { config: Config, force: bool },
    /// Hardware playback level in percent. The headset stores it, so it is not part of `Config`.
    SetPlaybackVolume { percent: u8 },
    SetStartup { enabled: bool },
    ImportNgenuity { preset_name: String },
    ShowUi,
    QuitDaemon,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    State(DaemonState),
    Ok(String),
    Error(String),
}

/// Send a single synchronous JSON-line request to the running tray daemon.
pub fn send_request(req: &IpcRequest, timeout_ms: u32) -> Result<IpcResponse, String> {
    let pipe_w = to_wide(PIPE_NAME);
    unsafe {
        let _ = WaitNamedPipeW(pipe_w.as_ptr(), timeout_ms);
    }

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
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(format!(
            "Cannot connect to HyperX EQ daemon (Win32 error {})",
            unsafe { GetLastError() }
        ));
    }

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
    let pipe_w = to_wide(PIPE_NAME);
    while !stop_flag.load(std::sync::atomic::Ordering::Acquire) {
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
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            std::thread::sleep(std::time::Duration::from_millis(250));
            continue;
        }

        let connected = unsafe { ConnectNamedPipe(handle, null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;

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
}

/// Connect briefly to unblock a waiting `ConnectNamedPipe` during daemon shutdown.
pub fn wake_pipe_for_shutdown() {
    let pipe_w = to_wide(PIPE_NAME);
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

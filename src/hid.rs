//! Native Win32 HID device discovery and overlapped I/O transport for HyperX Universal devices.
//!
//! Uses overlapped I/O with explicit `CancelIoEx` + completion wait on timeout so stack buffers
//! are never left referenced by pending IRPs, and supports zero-CPU event-driven notification waits.

use crate::log_warn;
use crate::protocol::{
    ALPHA2_BASE_PID, HYPERX_VID, Notification, REPORT_ACK, REPORT_LEN, REPORT_NOTIFICATION,
    UNIVERSAL_USAGE, UNIVERSAL_USAGE_PAGE, parse_notification,
};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::os::windows::ffi::OsStringExt;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetAttributes,
    HidD_GetHidGuid, HidD_GetPreparsedData, HidP_GetCaps,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_NO_MORE_ITEMS, GENERIC_READ, GENERIC_WRITE, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::core::GUID;

#[derive(Debug)]
pub enum HidError {
    NotFound,
    Io { op: &'static str, code: u32 },
    Timeout { op: &'static str },
    Disconnected,
}

impl fmt::Display for HidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "HyperX Cloud Alpha 2 Wireless base station not found"),
            Self::Io { op, code } => write!(f, "HID {op} failed (Win32 error {code})"),
            Self::Timeout { op } => write!(f, "no reply to the {op} query"),
            Self::Disconnected => write!(f, "HID device disconnected"),
        }
    }
}

impl std::error::Error for HidError {}

pub struct HidDevice {
    handle: HANDLE,
    read_event: HANDLE,
    write_event: HANDLE,
    input_len: usize,
    output_len: usize,
    path: String,
    pending_notifications: VecDeque<Notification>,
}

// Handle is owned exclusively by a single HidDevice instance.
unsafe impl Send for HidDevice {}

impl Drop for HidDevice {
    fn drop(&mut self) {
        unsafe {
            if !self.read_event.is_null() {
                CloseHandle(self.read_event);
            }
            if !self.write_event.is_null() {
                CloseHandle(self.write_event);
            }
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                CloseHandle(self.handle);
            }
        }
    }
}

/// Outcome of an interruptible wait on the HID input pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEvent {
    Notification(Notification),
    WokenBySignal,
    Timeout,
}

impl HidDevice {
    /// Discover and open the HyperX Cloud Alpha 2 Wireless Universal control HID interface
    /// (`VID_03F0&PID_08BE`, UsagePage `0xFF13`, Usage `0xFF00`).
    pub fn open_alpha2() -> Result<Self, HidError> {
        let mut hid_guid = GUID::from_u128(0);
        unsafe { HidD_GetHidGuid(&mut hid_guid) };

        let dev_info = unsafe {
            SetupDiGetClassDevsW(
                &hid_guid,
                null(),
                null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if dev_info == INVALID_HANDLE_VALUE as isize {
            return Err(HidError::Io {
                op: "SetupDiGetClassDevsW",
                code: unsafe { GetLastError() },
            });
        }

        let mut result = Err(HidError::NotFound);
        let mut index: u32 = 0;

        loop {
            let mut iface_data: SP_DEVICE_INTERFACE_DATA = unsafe { std::mem::zeroed() };
            iface_data.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;

            let ok = unsafe {
                SetupDiEnumDeviceInterfaces(dev_info, null(), &hid_guid, index, &mut iface_data)
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_NO_MORE_ITEMS {
                    result = Err(HidError::Io {
                        op: "SetupDiEnumDeviceInterfaces",
                        code: err,
                    });
                }
                break;
            }
            index += 1;

            let mut required_size: u32 = 0;
            unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    null_mut(),
                    0,
                    &mut required_size,
                    null_mut(),
                );
            }
            if required_size == 0 {
                continue;
            }

            let mut buf = vec![0u8; required_size as usize];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            unsafe {
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            }
            let ok = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    detail,
                    required_size,
                    null_mut(),
                    null_mut(),
                )
            };
            if ok == 0 {
                continue;
            }

            let path_ptr = unsafe { (*detail).DevicePath.as_ptr() };
            if let Some(dev) = try_open_matching(path_ptr) {
                result = Ok(dev);
                break;
            }
        }

        unsafe { SetupDiDestroyDeviceInfoList(dev_info) };
        result
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn pop_notification(&mut self) -> Option<Notification> {
        self.pending_notifications.pop_front()
    }

    /// Discard replies still queued on this handle, keeping notifications. Windows delivers every
    /// input report to every open handle, so another process's query can leave an old reply here
    /// that the next `transact` would mistake for its own.
    pub fn drain_input(&mut self) -> Result<(), HidError> {
        loop {
            match self.read_report(1) {
                Ok(pkt) => {
                    if let Some(notif) = parse_notification(&pkt) {
                        self.pending_notifications.push_back(notif);
                    }
                }
                Err(HidError::Timeout { .. }) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }

    /// Write a 64-byte Universal command payload (automatically prepending report ID 0x00
    /// only if the device's OutputReportByteLength is 65).
    pub fn write_report(&mut self, payload: &[u8; REPORT_LEN], timeout_ms: u32) -> Result<(), HidError> {
        let mut wire = vec![0u8; self.output_len];
        if self.output_len == REPORT_LEN + 1 {
            wire[0] = 0x00;
            wire[1..=REPORT_LEN].copy_from_slice(payload);
        } else {
            let n = self.output_len.min(REPORT_LEN);
            wire[..n].copy_from_slice(&payload[..n]);
        }

        unsafe { ResetEvent(self.write_event) };
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.write_event;
        let mut written: u32 = 0;

        let ok = unsafe {
            WriteFile(
                self.handle,
                wire.as_ptr(),
                wire.len() as u32,
                &mut written,
                &mut ov,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(classify_io_err("WriteFile", err));
            }
            let wait = unsafe { WaitForSingleObject(self.write_event, timeout_ms) };
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    CancelIoEx(self.handle, &ov);
                    let mut dummy = 0u32;
                    GetOverlappedResult(self.handle, &ov, &mut dummy, 1);
                }
                return Err(if wait == WAIT_TIMEOUT {
                    HidError::Timeout { op: "WriteFile" }
                } else {
                    HidError::Io {
                        op: "WaitForSingleObject(write)",
                        code: unsafe { GetLastError() },
                    }
                });
            }
            let ok2 = unsafe { GetOverlappedResult(self.handle, &ov, &mut written, 0) };
            if ok2 == 0 {
                return Err(classify_io_err("GetOverlappedResult(write)", unsafe {
                    GetLastError()
                }));
            }
        }
        Ok(())
    }

    /// Read one 64-byte Universal input report (stripping leading 0x00 report ID if InputReportByteLength == 65).
    pub fn read_report(&mut self, timeout_ms: u32) -> Result<[u8; REPORT_LEN], HidError> {
        let mut raw = vec![0u8; self.input_len];
        unsafe { ResetEvent(self.read_event) };
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.read_event;
        let mut read_bytes: u32 = 0;

        let ok = unsafe {
            ReadFile(
                self.handle,
                raw.as_mut_ptr(),
                raw.len() as u32,
                &mut read_bytes,
                &mut ov,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(classify_io_err("ReadFile", err));
            }
            let wait = unsafe { WaitForSingleObject(self.read_event, timeout_ms) };
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    CancelIoEx(self.handle, &ov);
                    let mut dummy = 0u32;
                    GetOverlappedResult(self.handle, &ov, &mut dummy, 1);
                }
                return Err(if wait == WAIT_TIMEOUT {
                    HidError::Timeout { op: "ReadFile" }
                } else {
                    HidError::Io {
                        op: "WaitForSingleObject(read)",
                        code: unsafe { GetLastError() },
                    }
                });
            }
            let ok2 = unsafe { GetOverlappedResult(self.handle, &ov, &mut read_bytes, 0) };
            if ok2 == 0 {
                return Err(classify_io_err("GetOverlappedResult(read)", unsafe {
                    GetLastError()
                }));
            }
        }

        let mut out = [0u8; REPORT_LEN];
        let src = if self.input_len == REPORT_LEN + 1 && raw.len() > REPORT_LEN {
            &raw[1..=REPORT_LEN]
        } else {
            let n = (read_bytes as usize).min(REPORT_LEN);
            &raw[..n]
        };
        out[..src.len()].copy_from_slice(src);
        Ok(out)
    }

    /// Send a command and wait for the matching `(expected_report_id, expected_sub_id)` response,
    /// after dropping stale replies so an old answer is never taken for this one,
    /// skipping ACK (`0xFF`) packets and buffering any unsolicited notifications (`0xFB`).
    pub fn transact(
        &mut self,
        request: &[u8; REPORT_LEN],
        expected_report: u8,
        expected_sub: u8,
        timeout_ms: u32,
    ) -> Result<[u8; REPORT_LEN], HidError> {
        self.drain_input()?;
        self.write_report(request, timeout_ms)?;

        let op = query_name(expected_report);
        let mut other: Vec<[u8; 2]> = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        loop {
            let remaining_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u32::MAX as u128) as u32;
            let pkt = match self.read_report(remaining_ms.max(1)) {
                Ok(pkt) => pkt,
                Err(HidError::Timeout { .. }) => {
                    // Says what the station did send instead, for the next "not responding" report.
                    let seen: Vec<String> =
                        other.iter().map(|h| format!("{:02X} {:02X}", h[0], h[1])).collect();
                    log_warn!(
                        "No reply to the {op} query within {timeout_ms} ms; other packets: [{}]",
                        seen.join(", ")
                    );
                    return Err(HidError::Timeout { op });
                }
                Err(e) => return Err(e),
            };

            if pkt[0] == expected_report && pkt[1] == expected_sub {
                return Ok(pkt);
            }
            if pkt[0] == REPORT_NOTIFICATION
                && let Some(notif) = parse_notification(&pkt)
            {
                self.pending_notifications.push_back(notif);
            }
            if other.len() < 8 {
                other.push([pkt[0], pkt[1]]);
            }
            if Instant::now() >= deadline {
                return Err(HidError::Timeout { op });
            }
        }
    }

    /// Send a write command and wait for the device's `0xFF` ACK (or brief timeout fallback).
    pub fn write_and_wait_ack(
        &mut self,
        request: &[u8; REPORT_LEN],
        timeout_ms: u32,
    ) -> Result<(), HidError> {
        self.drain_input()?;
        self.write_report(request, timeout_ms)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        while Instant::now() < deadline {
            let rem = deadline
                .duration_since(Instant::now())
                .as_millis()
                .min(u32::MAX as u128) as u32;
            match self.read_report(rem.max(1)) {
                Ok(pkt) if pkt[0] == REPORT_ACK => return Ok(()),
                Ok(pkt) if pkt[0] == REPORT_NOTIFICATION => {
                    if let Some(notif) = parse_notification(&pkt) {
                        self.pending_notifications.push_back(notif);
                    }
                }
                Ok(_) => return Ok(()),
                Err(HidError::Timeout { .. }) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Zero-CPU overlapped wait for either an incoming HID notification or an external Win32 wake event.
    ///
    /// Replies to other programs' queries reach this handle too; they are skipped, so a query from
    /// `--status` or NGENUITY does not count as a headset event.
    pub fn wait_notification_or_signal(
        &mut self,
        signal_event: HANDLE,
        timeout_ms: u32,
    ) -> Result<WaitEvent, HidError> {
        if let Some(n) = self.pending_notifications.pop_front() {
            return Ok(WaitEvent::Notification(n));
        }
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        loop {
            let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
            if left == 0 {
                return Ok(WaitEvent::Timeout);
            }
            if let Some(event) = self.wait_once(signal_event, left)? {
                return Ok(event);
            }
        }
    }

    /// One read of the input pipe; `None` when it delivered a packet that is not a notification.
    fn wait_once(
        &mut self,
        signal_event: HANDLE,
        timeout_ms: u32,
    ) -> Result<Option<WaitEvent>, HidError> {

        let mut raw = vec![0u8; self.input_len];
        unsafe { ResetEvent(self.read_event) };
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.read_event;
        let mut read_bytes: u32 = 0;

        let ok = unsafe {
            ReadFile(
                self.handle,
                raw.as_mut_ptr(),
                raw.len() as u32,
                &mut read_bytes,
                &mut ov,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(classify_io_err("ReadFile(wait)", err));
            }
            let handles = [signal_event, self.read_event];
            let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) };
            if wait == WAIT_OBJECT_0 {
                // External signal fired; cancel the pending read cleanly before returning.
                unsafe {
                    CancelIoEx(self.handle, &ov);
                    let mut dummy = 0u32;
                    GetOverlappedResult(self.handle, &ov, &mut dummy, 1);
                }
                return Ok(Some(WaitEvent::WokenBySignal));
            } else if wait == WAIT_OBJECT_0 + 1 {
                let ok2 = unsafe { GetOverlappedResult(self.handle, &ov, &mut read_bytes, 0) };
                if ok2 == 0 {
                    return Err(classify_io_err("GetOverlappedResult(wait)", unsafe {
                        GetLastError()
                    }));
                }
            } else {
                unsafe {
                    CancelIoEx(self.handle, &ov);
                    let mut dummy = 0u32;
                    GetOverlappedResult(self.handle, &ov, &mut dummy, 1);
                }
                if wait == WAIT_TIMEOUT {
                    return Ok(Some(WaitEvent::Timeout));
                }
                return Err(HidError::Io {
                    op: "WaitForMultipleObjects",
                    code: unsafe { GetLastError() },
                });
            }
        }

        let mut out = [0u8; REPORT_LEN];
        let src = if self.input_len == REPORT_LEN + 1 && raw.len() > REPORT_LEN {
            &raw[1..=REPORT_LEN]
        } else {
            let n = (read_bytes as usize).min(REPORT_LEN);
            &raw[..n]
        };
        out[..src.len()].copy_from_slice(src);

        Ok(parse_notification(&out).map(WaitEvent::Notification))
    }
}

/// Readable name of the query whose reply has this report ID, for logs and errors.
fn query_name(reply_report: u8) -> &'static str {
    use crate::protocol::{
        RESP_DEVICE_INFO, RESP_GENERIC_AUDIO, RESP_LED_BRIGHTNESS, RESP_ONBOARD_EQ,
        RESP_PROMPT_SOUND, RESP_RF_BATTERY, RESP_RF_CONNECTION,
    };
    match reply_report {
        RESP_DEVICE_INFO => "device info",
        RESP_LED_BRIGHTNESS => "light brightness",
        RESP_RF_BATTERY => "battery",
        RESP_RF_CONNECTION => "wireless link",
        RESP_GENERIC_AUDIO => "audio settings",
        RESP_PROMPT_SOUND => "notification sound",
        RESP_ONBOARD_EQ => "onboard EQ",
        _ => "headset",
    }
}

fn try_open_matching(path_ptr: *const u16) -> Option<HidDevice> {
    let handle = unsafe {
        CreateFileW(
            path_ptr,
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return None;
    }

    let mut attrs: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attrs.Size = std::mem::size_of::<HIDD_ATTRIBUTES>() as u32;
    let attr_ok = unsafe { HidD_GetAttributes(handle, &mut attrs) };
    if attr_ok == 0 || attrs.VendorID != HYPERX_VID || attrs.ProductID != ALPHA2_BASE_PID {
        unsafe { CloseHandle(handle) };
        return None;
    }

    let mut preparsed = 0isize;
    let pp_ok = unsafe { HidD_GetPreparsedData(handle, &mut preparsed) };
    if pp_ok == 0 || preparsed == 0 {
        unsafe { CloseHandle(handle) };
        return None;
    }

    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    let cap_status = unsafe { HidP_GetCaps(preparsed, &mut caps) };
    unsafe { HidD_FreePreparsedData(preparsed) };

    if cap_status != HIDP_STATUS_SUCCESS
        || caps.UsagePage != UNIVERSAL_USAGE_PAGE
        || caps.Usage != UNIVERSAL_USAGE
        || (caps.InputReportByteLength as usize) < REPORT_LEN
        || (caps.OutputReportByteLength as usize) < REPORT_LEN
    {
        unsafe { CloseHandle(handle) };
        return None;
    }

    let read_event = unsafe { CreateEventW(null(), 1, 0, null()) };
    let write_event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if read_event.is_null() || write_event.is_null() {
        unsafe {
            if !read_event.is_null() {
                CloseHandle(read_event);
            }
            if !write_event.is_null() {
                CloseHandle(write_event);
            }
            CloseHandle(handle);
        }
        return None;
    }

    let path = wide_ptr_to_string(path_ptr);
    Some(HidDevice {
        handle,
        read_event,
        write_event,
        input_len: caps.InputReportByteLength as usize,
        output_len: caps.OutputReportByteLength as usize,
        path,
        pending_notifications: VecDeque::new(),
    })
}

fn wide_ptr_to_string(ptr: *const u16) -> String {
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        OsString::from_wide(slice).to_string_lossy().into_owned()
    }
}

fn classify_io_err(op: &'static str, code: u32) -> HidError {
    // ERROR_DEVICE_NOT_CONNECTED (1167), ERROR_GEN_FAILURE (31), ERROR_BAD_COMMAND (22)
    if matches!(code, 22 | 31 | 1167) {
        HidError::Disconnected
    } else {
        HidError::Io { op, code }
    }
}

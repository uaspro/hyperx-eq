//! Windows startup registration (HKCU Run), single-instance mutex, and CPU-load priority hardening.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, CreateMutexW, GetCurrentProcess, OpenMutexW,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SYNCHRONIZATION_SYNCHRONIZE,
    SetPriorityClass, SetProcessInformation,
};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "HyperXEQ";
/// Held by the tray daemon for its whole life. The installer checks the same name.
pub const SINGLETON_MUTEX_NAME: &str = r"Local\HyperXEQ_SingleInstance_v1";

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Guard holding the Windows named mutex for single-instance enforcement.
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// Acquire a per-session single-instance mutex. Returns `Ok(None)` if another instance is already running.
pub fn acquire_single_instance() -> Result<Option<SingleInstanceGuard>, String> {
    acquire_named_instance(SINGLETON_MUTEX_NAME)
}

pub fn acquire_named_instance(name: &str) -> Result<Option<SingleInstanceGuard>, String> {
    let name = to_wide(name);
    let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(format!(
            "CreateMutexW failed (Win32 error {})",
            unsafe { GetLastError() }
        ));
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(handle) };
        return Ok(None);
    }
    Ok(Some(SingleInstanceGuard { handle }))
}

/// True while a process holds the named single-instance mutex. It only opens the mutex, so a
/// daemon starting at the same moment still gets it.
pub fn instance_running(name: &str) -> bool {
    let name = to_wide(name);
    let handle = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        // An elevated daemon's mutex exists even when this process may not open it.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    unsafe { CloseHandle(handle) };
    true
}

/// Elevate process priority and disable Windows 11 EcoQoS power throttling so HID reconnect
/// detection and EQ re-application stay instantaneous even at 100% PC CPU load.
pub fn harden_process_priority() {
    unsafe {
        let proc = GetCurrentProcess();
        let _ = SetPriorityClass(proc, ABOVE_NORMAL_PRIORITY_CLASS);

        let mut throttle = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0, // explicitly disable EcoQoS throttling
        };
        let _ = SetProcessInformation(
            proc,
            ProcessPowerThrottling,
            &mut throttle as *mut _ as *const _,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

pub fn is_startup_enabled() -> bool {
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    let mut hkey: HKEY = null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if rc != 0 {
        return false;
    }
    let mut reg_type: u32 = 0;
    let mut size: u32 = 0;
    let qrc = unsafe {
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            null(),
            &mut reg_type,
            null_mut(),
            &mut size,
        )
    };
    unsafe { RegCloseKey(hkey) };
    qrc == 0 && reg_type == REG_SZ && size > 2
}

pub fn install_startup() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let cmd = format!("\"{}\" --background", exe.display());
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    let val_data = to_wide(&cmd);

    let mut hkey: HKEY = null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey) };
    if rc != 0 {
        return Err(format!("RegOpenKeyExW failed with error {rc}"));
    }
    let bytes_len = (val_data.len() * std::mem::size_of::<u16>()) as u32;
    let src = unsafe {
        RegSetValueExW(
            hkey,
            val_name.as_ptr(),
            0,
            REG_SZ,
            val_data.as_ptr() as *const u8,
            bytes_len,
        )
    };
    unsafe { RegCloseKey(hkey) };
    if src != 0 {
        return Err(format!("RegSetValueExW failed with error {src}"));
    }
    Ok(cmd)
}

pub fn uninstall_startup() -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);

    let mut hkey: HKEY = null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey) };
    if rc != 0 {
        return Err(format!("RegOpenKeyExW failed with error {rc}"));
    }
    let drc = unsafe { RegDeleteValueW(hkey, val_name.as_ptr()) };
    unsafe { RegCloseKey(hkey) };
    // ERROR_FILE_NOT_FOUND (2) means already removed
    if drc != 0 && drc != 2 {
        return Err(format!("RegDeleteValueW failed with error {drc}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- WP-D: Hardening and release ----

    #[test]
    fn instance_check_sees_a_held_mutex_without_taking_it() {
        let name = format!(r"Local\HyperXEQ_test_instance_{}", std::process::id());
        assert!(!instance_running(&name));

        let guard = acquire_named_instance(&name).unwrap().expect("first owner");
        assert!(instance_running(&name));
        assert!(acquire_named_instance(&name).unwrap().is_none());

        drop(guard);
        // The check opened the mutex only briefly, so nothing keeps it alive afterwards.
        assert!(!instance_running(&name));
        assert!(acquire_named_instance(&name).unwrap().is_some());
    }
}

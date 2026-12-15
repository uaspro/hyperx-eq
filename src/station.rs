//! Software replug of the base station: restarts its USB devices the way unplugging it would.
//!
//! The station is a small USB hub with two devices behind it: the control MCU (`PID_08BE`) and the
//! audio codec (`PID_0ABE`). Power-cycling the USB port that hub is plugged into re-enumerates
//! both. It needs admin rights, so the window starts `hyperx-eq --restart-station` elevated only
//! when the user asks for it.

use crate::ipc::{ConnectionState, DaemonState};
use crate::log_warn;
use crate::startup::to_wide;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANCELLED, GENERIC_WRITE, GetLastError,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DRP_ADDRESS, CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Child, CM_Get_DevNode_Registry_PropertyW,
    CM_Get_Device_IDW, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW,
    CM_Get_Parent, CM_Get_Sibling, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
    DI_NEEDREBOOT, DI_NEEDRESTART, DICS_FLAG_CONFIGSPECIFIC, DICS_PROPCHANGE, DIF_PROPERTYCHANGE,
    DIGCF_ALLCLASSES, DIGCF_PRESENT, SP_CLASSINSTALL_HEADER, SP_DEVINFO_DATA,
    SP_DEVINSTALL_PARAMS_W, SP_PROPCHANGE_PARAMS, SetupDiCallClassInstaller,
    SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceInstallParamsW, SetupDiGetDeviceInstanceIdW,
    SetupDiOpenDeviceInfoW, SetupDiSetClassInstallParamsW,
};
use windows_sys::Win32::Devices::Usb::{
    GUID_DEVINTERFACE_USB_HUB, IOCTL_USB_HUB_CYCLE_PORT, USB_CYCLE_PORT_PARAMS,
};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

const STATION_PREFIX: &str = r"USB\VID_03F0&PID_08BE\";
const HYPERX_PREFIX: &str = r"USB\VID_03F0&";

/// Exit code `hyperx-eq --restart-station` uses when the base station is not plugged in.
pub const EXIT_NOT_FOUND: u8 = 2;

/// Upper bound for waiting on a fresh verified station response after Windows restarts the USB hub.
pub const RECOVERY_WAIT_LIMIT: Duration = Duration::from_secs(24);
/// Interval between daemon state polls while confirming recovery.
pub const RECOVERY_POLL_STEP: Duration = Duration::from_millis(300);

/// Result of a verified base station restart, after monitoring has resumed and a fresh query succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// A fresh device-info read succeeded and the wireless headset is live.
    Recovered { message: String },
    /// A fresh device-info read succeeded, so the base station answers, while the headset is asleep.
    StationReadyHeadsetSleeping { message: String },
}

impl RecoveryOutcome {
    pub fn message(&self) -> &str {
        match self {
            Self::Recovered { message } | Self::StationReadyHeadsetSleeping { message } => message,
        }
    }
}

/// Orchestrate an explicit station restart:
/// 1. Ask the daemon to release its HID handle and confirm release.
/// 2. Run the targeted elevated restart only after release succeeds.
/// 3. Always resume monitoring on every exit (including cancellation and failures).
/// 4. Wait up to `wait_limit` for a fresh successful device query (`station_reads` advanced),
///    distinguishing a responsive station with a sleeping headset from an unresponsive station.
pub fn run_recovery<P, R, Q, S>(
    mut pause: P,
    restart: R,
    mut poll_state: Q,
    mut sleep: S,
    wait_limit: Duration,
    poll_step: Duration,
) -> Result<RecoveryOutcome, String>
where
    P: FnMut(bool) -> Result<DaemonState, String>,
    R: FnOnce() -> Result<String, String>,
    Q: FnMut() -> Result<DaemonState, String>,
    S: FnMut(Duration),
{
    let before = match pause(true) {
        Ok(state) => state,
        Err(err) => {
            let _ = pause(false);
            return Err(err);
        }
    };
    let before_reads = before.station_reads;

    let restart_res = restart();

    // Always resume monitoring, including on cancellation or failure.
    let mut resumed = pause(false);
    if resumed.is_err() {
        sleep(Duration::from_millis(150));
        resumed = pause(false);
    }

    restart_res?;
    if let Err(err) = resumed {
        return Err(format!(
            "Windows restarted the base station, but monitoring did not resume ({err})"
        ));
    }

    let step = poll_step.max(Duration::from_millis(1));
    let mut waited = Duration::ZERO;
    let mut last_state: Option<DaemonState> = None;

    loop {
        if let Ok(st) = poll_state() {
            let fresh_read = st.station_reads != before_reads;
            if fresh_read {
                match st.connection {
                    ConnectionState::Active | ConnectionState::Bypassed => {
                        return Ok(RecoveryOutcome::Recovered {
                            message: "Base station restarted and responding".to_owned(),
                        });
                    }
                    ConnectionState::HeadsetSleeping => {
                        return Ok(RecoveryOutcome::StationReadyHeadsetSleeping {
                            message: "Base station is responding (headset is asleep)".to_owned(),
                        });
                    }
                    ConnectionState::NotResponding => {
                        return Err(
                            "Windows restarted the base station, but it stopped responding again. Unplug it from USB and plug it back in."
                                .to_owned(),
                        );
                    }
                    ConnectionState::Reconnecting
                    | ConnectionState::Error
                    | ConnectionState::Disconnected => {}
                }
            } else if st.connection == ConnectionState::NotResponding {
                return Err(
                    "Base station is still not responding after restart. Unplug it from USB and plug it back in."
                        .to_owned(),
                );
            }
            last_state = Some(st);
        }

        if waited >= wait_limit {
            break;
        }
        let next = step.min(wait_limit.saturating_sub(waited));
        sleep(next);
        waited = waited.saturating_add(next);
    }

    match last_state.map(|s| s.connection) {
        Some(ConnectionState::Disconnected) => Err(
            "Windows restarted the base station, but it has not reconnected yet. Try unplugging and replugging it."
                .to_owned(),
        ),
        _ => Err(
            "Windows restarted the base station, but it did not answer a fresh query in time. Try unplugging and replugging it."
                .to_owned(),
        ),
    }
}

/// Bound a real wall-clock sleep helper for `run_recovery`.
pub fn wait_with_deadline(deadline: Instant, step: Duration) {
    let left = deadline.saturating_duration_since(Instant::now());
    if !left.is_zero() {
        std::thread::sleep(step.min(left));
    }
}

/// Run `hyperx-eq --restart-station` elevated. Windows asks the user for admin rights first.
pub fn restart_elevated() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not find the app: {e}"))?;
    let file = to_wide(&exe.to_string_lossy());
    let verb = to_wide("runas");
    let params = to_wide("--restart-station");
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let err = unsafe { GetLastError() };
        return Err(if err == ERROR_CANCELLED {
            "Restart cancelled".to_owned()
        } else {
            format!("Could not start the restart (Win32 error {err})")
        });
    }
    let process = info.hProcess;
    let finished = unsafe { WaitForSingleObject(process, 90_000) } == WAIT_OBJECT_0;
    let mut code = 1u32;
    unsafe {
        GetExitCodeProcess(process, &mut code);
        CloseHandle(process);
    }
    match (finished, code) {
        (false, _) => Err("The base station restart is taking too long".to_owned()),
        (true, 0) => Ok("Base station restarted".to_owned()),
        (true, c) if c == EXIT_NOT_FOUND as u32 => Err("Base station not found".to_owned()),
        _ => Err("Could not restart the base station. Details are in the log.".to_owned()),
    }
}

/// What to restart: the station's own hub when nothing else hangs off it, else only its devices.
pub fn choose_targets(
    station: &str,
    parent: Option<&str>,
    parent_children: &[String],
) -> Vec<String> {
    let is_hyperx = |id: &str| starts_with_ignore_case(id, HYPERX_PREFIX);
    if let Some(parent) = parent {
        let is_usb_hub = starts_with_ignore_case(parent, r"USB\")
            && !parent.to_ascii_uppercase().contains("ROOT_HUB");
        if is_usb_hub && !parent_children.is_empty() && parent_children.iter().all(|c| is_hyperx(c))
        {
            return vec![parent.to_owned()];
        }
        let own: Vec<String> = parent_children
            .iter()
            .filter(|c| is_hyperx(c))
            .cloned()
            .collect();
        if !own.is_empty() {
            return own;
        }
    }
    vec![station.to_owned()]
}

fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Instance IDs to restart, or `None` when the station is not plugged in.
pub fn find_targets() -> Result<Option<Vec<String>>, String> {
    let Some(station) = find_station_devnode()? else {
        return Ok(None);
    };
    let station_id = device_id(station)?;
    let mut parent = 0u32;
    if unsafe { CM_Get_Parent(&mut parent, station, 0) } != CR_SUCCESS {
        return Ok(Some(choose_targets(&station_id, None, &[])));
    }
    let parent_id = device_id(parent)?;
    let mut children = Vec::new();
    let mut child = 0u32;
    if unsafe { CM_Get_Child(&mut child, parent, 0) } == CR_SUCCESS {
        loop {
            children.push(device_id(child)?);
            let mut next = 0u32;
            if unsafe { CM_Get_Sibling(&mut next, child, 0) } != CR_SUCCESS {
                break;
            }
            child = next;
        }
    }
    Ok(Some(choose_targets(
        &station_id,
        Some(&parent_id),
        &children,
    )))
}

/// Restart the targets like a replug: power-cycle the hub port each one is plugged into.
/// Needs to run elevated. A port cycle is a surprise removal, so no app can veto it; the stop and
/// start Device Manager does is vetoed by `audiodg.exe` while the station's audio endpoints are
/// open, and Windows then only asks for a reboot. That stop and start remains the fallback when a
/// port cannot be cycled. `pnputil /restart-device` is not used: it exits with 0 on failure.
pub fn restart(targets: &[String]) -> Result<(), String> {
    for id in targets {
        if let Err(e) = cycle_port(id) {
            log_warn!("Could not power-cycle the USB port of {id} ({e}); stopping and starting it instead");
            restart_one(id)?;
        }
    }
    Ok(())
}

/// Power-cycle the port of the hub that `id` is plugged into (`IOCTL_USB_HUB_CYCLE_PORT`).
fn cycle_port(id: &str) -> Result<(), String> {
    let wide = to_wide(id);
    let mut devinst = 0u32;
    let rc = unsafe { CM_Locate_DevNodeW(&mut devinst, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    if rc != CR_SUCCESS {
        return Err(format!("device not found, CONFIGRET {rc}"));
    }
    // For a USB device, the address is its port number on the parent hub.
    let mut port = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            devinst,
            CM_DRP_ADDRESS,
            null_mut(),
            (&mut port as *mut u32).cast(),
            &mut len,
            0,
        )
    };
    if rc != CR_SUCCESS || port == 0 {
        return Err(format!("no port number, CONFIGRET {rc}"));
    }
    let mut hub = 0u32;
    let rc = unsafe { CM_Get_Parent(&mut hub, devinst, 0) };
    if rc != CR_SUCCESS {
        return Err(format!("no parent hub, CONFIGRET {rc}"));
    }
    let hub_path = hub_interface(&device_id(hub)?)?;
    let handle = unsafe {
        CreateFileW(
            hub_path.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(format!("could not open the hub, Win32 error {}", unsafe {
            GetLastError()
        }));
    }
    let mut params = USB_CYCLE_PORT_PARAMS {
        ConnectionIndex: port,
        StatusReturned: 0,
    };
    let size = std::mem::size_of::<USB_CYCLE_PORT_PARAMS>() as u32;
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_USB_HUB_CYCLE_PORT,
            (&params as *const USB_CYCLE_PORT_PARAMS).cast(),
            size,
            (&mut params as *mut USB_CYCLE_PORT_PARAMS).cast(),
            size,
            &mut returned,
            null_mut(),
        )
    };
    let err = unsafe { GetLastError() };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return Err(if err == ERROR_ACCESS_DENIED {
            "needs admin rights".to_owned()
        } else {
            format!("port {port}, Win32 error {err}")
        });
    }
    Ok(())
}

/// Device interface path of a USB hub, NUL-terminated for `CreateFileW`.
fn hub_interface(hub_id: &str) -> Result<Vec<u16>, String> {
    let wide = to_wide(hub_id);
    let mut len = 0u32;
    let rc = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &GUID_DEVINTERFACE_USB_HUB,
            wide.as_ptr(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if rc != CR_SUCCESS || len <= 1 {
        return Err(format!("{hub_id} is not a USB hub, CONFIGRET {rc}"));
    }
    let mut buf = vec![0u16; len as usize];
    let rc = unsafe {
        CM_Get_Device_Interface_ListW(
            &GUID_DEVINTERFACE_USB_HUB,
            wide.as_ptr(),
            buf.as_mut_ptr(),
            len,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    let path = wide_to_string(&buf);
    if rc != CR_SUCCESS || path.is_empty() {
        return Err(format!("{hub_id} has no hub interface, CONFIGRET {rc}"));
    }
    Ok(to_wide(&path))
}

fn restart_one(id: &str) -> Result<(), String> {
    let set = unsafe { SetupDiCreateDeviceInfoList(null(), null_mut()) };
    if set == INVALID_HANDLE_VALUE as isize {
        return Err(format!("Could not open {id} (Win32 error {})", unsafe {
            GetLastError()
        }));
    }
    let result = (|| {
        let mut info: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
        let wide = to_wide(id);
        if unsafe { SetupDiOpenDeviceInfoW(set, wide.as_ptr(), null_mut(), 0, &mut info) } == 0 {
            return Err(format!("Could not open {id} (Win32 error {})", unsafe {
                GetLastError()
            }));
        }
        let params = SP_PROPCHANGE_PARAMS {
            ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                InstallFunction: DIF_PROPERTYCHANGE,
            },
            StateChange: DICS_PROPCHANGE,
            Scope: DICS_FLAG_CONFIGSPECIFIC,
            HwProfile: 0,
        };
        let set_ok = unsafe {
            SetupDiSetClassInstallParamsW(
                set,
                &info,
                &params.ClassInstallHeader,
                std::mem::size_of::<SP_PROPCHANGE_PARAMS>() as u32,
            )
        };
        if set_ok == 0 || unsafe { SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set, &info) } == 0
        {
            let err = unsafe { GetLastError() };
            return Err(if err == ERROR_ACCESS_DENIED {
                "Restarting the base station needs admin rights".to_owned()
            } else {
                format!("Windows could not restart {id} (Win32 error {err})")
            });
        }
        let mut install: SP_DEVINSTALL_PARAMS_W = unsafe { std::mem::zeroed() };
        install.cbSize = std::mem::size_of::<SP_DEVINSTALL_PARAMS_W>() as u32;
        let got = unsafe { SetupDiGetDeviceInstallParamsW(set, &info, &mut install) };
        if got != 0 && install.Flags & (DI_NEEDREBOOT | DI_NEEDRESTART) != 0 {
            return Err("Windows needs a restart to finish restarting the base station".to_owned());
        }
        Ok(())
    })();
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    result
}

fn find_station_devnode() -> Result<Option<u32>, String> {
    let usb = to_wide("USB");
    let set = unsafe {
        SetupDiGetClassDevsW(
            null(),
            usb.as_ptr(),
            std::ptr::null_mut(),
            DIGCF_ALLCLASSES | DIGCF_PRESENT,
        )
    };
    if set == INVALID_HANDLE_VALUE as isize {
        return Err("Could not list USB devices".into());
    }
    let mut found = None;
    for index in 0.. {
        let mut info: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
        if unsafe { SetupDiEnumDeviceInfo(set, index, &mut info) } == 0 {
            break;
        }
        let mut buf = [0u16; 512];
        let mut needed = 0u32;
        let ok = unsafe {
            SetupDiGetDeviceInstanceIdW(set, &info, buf.as_mut_ptr(), buf.len() as u32, &mut needed)
        };
        if ok != 0 && starts_with_ignore_case(&wide_to_string(&buf), STATION_PREFIX) {
            found = Some(info.DevInst);
            break;
        }
    }
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    Ok(found)
}

fn device_id(devinst: u32) -> Result<String, String> {
    let mut buf = [0u16; 512];
    let rc = unsafe { CM_Get_Device_IDW(devinst, buf.as_mut_ptr(), buf.len() as u32, 0) };
    if rc != CR_SUCCESS {
        return Err(format!("Could not read a USB device ID (CONFIGRET {rc})"));
    }
    Ok(wide_to_string(&buf))
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic serial and hub instance; the repository is public.
    const STATION: &str = r"USB\VID_03F0&PID_08BE\TEST000001";
    const CODEC: &str = r"USB\VID_03F0&PID_0ABE\TEST000001";
    const HUB: &str = r"USB\VID_05E3&PID_0608\7&1A2B3C4D&0&2";

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn restarts_the_stations_own_hub_like_a_replug() {
        let children = ids(&[STATION, CODEC]);
        assert_eq!(choose_targets(STATION, Some(HUB), &children), ids(&[HUB]));
    }

    #[test]
    fn never_restarts_a_hub_shared_with_other_devices() {
        let children = ids(&[STATION, CODEC, r"USB\VID_046D&PID_C52B\5&1"]);
        assert_eq!(
            choose_targets(STATION, Some(HUB), &children),
            ids(&[STATION, CODEC])
        );
    }

    #[test]
    fn never_restarts_a_root_hub() {
        let root = r"USB\ROOT_HUB30\4&2";
        let children = ids(&[STATION]);
        assert_eq!(
            choose_targets(STATION, Some(root), &children),
            ids(&[STATION])
        );
    }

    #[test]
    fn falls_back_to_the_station_alone() {
        assert_eq!(choose_targets(STATION, None, &[]), ids(&[STATION]));
    }

    fn state(connection: ConnectionState, station_reads: u64) -> DaemonState {
        DaemonState {
            connection,
            serial: Some("TEST0001".to_owned()),
            mcu_fw: Some(24873),
            headset_fw: Some(0x3129),
            battery: None,
            battery_minutes_left: None,
            playback_volume: None,
            playback_muted: None,
            chat_mix_level: None,
            microphone: None,
            prompt_mode: None,
            led_brightness: None,
            startup_enabled: false,
            config: crate::config::Config::default(),
            syncing: false,
            last_message: String::new(),
            last_sync_unix_seconds: None,
            station_reads,
            onboard_profiles: None,
            shortcuts: None,
            station_buttons: None,
        }
    }

    #[test]
    fn recovery_succeeds_only_after_delayed_fresh_read() {
        let mut pause_calls = Vec::new();
        let mut polls = vec![
            Ok(state(ConnectionState::Reconnecting, 4)),
            Ok(state(ConnectionState::Reconnecting, 4)),
            // Fresh device-info read just landed; connection settles on next poll.
            Ok(state(ConnectionState::Reconnecting, 5)),
            Ok(state(ConnectionState::Active, 5)),
        ]
        .into_iter();

        let res = run_recovery(
            |paused| {
                pause_calls.push(paused);
                Ok(state(ConnectionState::Reconnecting, 4))
            },
            || Ok("Windows restarted".to_owned()),
            || polls.next().unwrap_or_else(|| Ok(state(ConnectionState::Active, 5))),
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        );

        assert_eq!(pause_calls, vec![true, false]);
        assert!(matches!(res, Ok(RecoveryOutcome::Recovered { .. })));
    }

    #[test]
    fn recovery_aborts_on_failed_release_without_running_restart() {
        let mut pause_calls = Vec::new();
        let mut restarted = false;

        let res = run_recovery(
            |paused| {
                pause_calls.push(paused);
                if paused {
                    Err("The app could not release the base station for restart".to_owned())
                } else {
                    Ok(state(ConnectionState::NotResponding, 4))
                }
            },
            || {
                restarted = true;
                Ok("should not run".to_owned())
            },
            || Ok(state(ConnectionState::Active, 5)),
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        );

        assert!(!restarted);
        assert_eq!(pause_calls, vec![true, false]);
        assert!(res.is_err());
    }

    #[test]
    fn recovery_resumes_monitoring_when_restart_is_cancelled() {
        let mut pause_calls = Vec::new();

        let res = run_recovery(
            |paused| {
                pause_calls.push(paused);
                Ok(state(ConnectionState::Reconnecting, 4))
            },
            || Err("Restart cancelled".to_owned()),
            || Ok(state(ConnectionState::Active, 5)),
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        );

        assert_eq!(pause_calls, vec![true, false]);
        assert_eq!(res, Err("Restart cancelled".to_owned()));
    }

    #[test]
    fn recovery_distinguishes_responsive_station_with_sleeping_headset() {
        let mut pause_calls = Vec::new();
        let mut polls = vec![
            Ok(state(ConnectionState::Reconnecting, 4)),
            Ok(state(ConnectionState::HeadsetSleeping, 5)),
        ]
        .into_iter();

        let res = run_recovery(
            |paused| {
                pause_calls.push(paused);
                Ok(state(ConnectionState::Reconnecting, 4))
            },
            || Ok("Windows restarted".to_owned()),
            || {
                polls
                    .next()
                    .unwrap_or_else(|| Ok(state(ConnectionState::HeadsetSleeping, 5)))
            },
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        );

        assert_eq!(pause_calls, vec![true, false]);
        assert!(matches!(
            res,
            Ok(RecoveryOutcome::StationReadyHeadsetSleeping { .. })
        ));
    }

    #[test]
    fn recovery_rejects_old_cached_active_state_without_new_read() {
        let mut pause_calls = Vec::new();
        let mut poll_count = 0usize;

        let res = run_recovery(
            |paused| {
                pause_calls.push(paused);
                Ok(state(ConnectionState::Active, 4))
            },
            || Ok("Windows restarted".to_owned()),
            || {
                poll_count += 1;
                // Same station_reads=4 as before restart: stale state must NEVER satisfy recovery.
                Ok(state(ConnectionState::Active, 4))
            },
            |_| {},
            Duration::from_secs(2),
            Duration::from_millis(500),
        );

        assert_eq!(pause_calls, vec![true, false]);
        assert!(poll_count >= 2);
        assert!(res.is_err());
    }

    #[test]
    fn recovery_fails_on_repeated_ack_only_unresponsive_station() {
        let mut pause_calls = Vec::new();
        let mut polls = vec![
            Ok(state(ConnectionState::Reconnecting, 4)),
            Ok(state(ConnectionState::Error, 4)),
            Ok(state(ConnectionState::NotResponding, 4)),
        ]
        .into_iter();

        let res = run_recovery(
            |paused| {
                pause_calls.push(paused);
                Ok(state(ConnectionState::Reconnecting, 4))
            },
            || Ok("Windows restarted".to_owned()),
            || {
                polls
                    .next()
                    .unwrap_or_else(|| Ok(state(ConnectionState::NotResponding, 4)))
            },
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        );

        assert_eq!(pause_calls, vec![true, false]);
        let msg = res.unwrap_err();
        assert!(msg.contains("not responding"));
    }
}

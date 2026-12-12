//! Software replug of the base station: restarts its USB devices the way unplugging it would.
//!
//! The station is a small USB hub with two devices behind it: the control MCU (`PID_08BE`) and the
//! audio codec (`PID_0ABE`). Restarting that hub re-enumerates both. It needs admin rights, so the
//! window starts `hyperx-eq --restart-station` elevated only when the user asks for it.

use crate::startup::to_wide;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANCELLED, GetLastError, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Child, CM_Get_Device_IDW, CM_Get_Parent, CM_Get_Sibling, CR_SUCCESS, DI_NEEDREBOOT,
    DI_NEEDRESTART, DICS_FLAG_CONFIGSPECIFIC, DICS_PROPCHANGE, DIF_PROPERTYCHANGE,
    DIGCF_ALLCLASSES, DIGCF_PRESENT, SP_CLASSINSTALL_HEADER, SP_DEVINFO_DATA,
    SP_DEVINSTALL_PARAMS_W, SP_PROPCHANGE_PARAMS, SetupDiCallClassInstaller,
    SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceInstallParamsW, SetupDiGetDeviceInstanceIdW,
    SetupDiOpenDeviceInfoW, SetupDiSetClassInstallParamsW,
};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

const STATION_PREFIX: &str = r"USB\VID_03F0&PID_08BE\";
const HYPERX_PREFIX: &str = r"USB\VID_03F0&";

/// Exit code `hyperx-eq --restart-station` uses when the base station is not plugged in.
pub const EXIT_NOT_FOUND: u8 = 2;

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

/// Restart the targets the way Device Manager does (stop and start, never left disabled).
/// Needs to run elevated. `pnputil /restart-device` is not used: it exits with 0 on failure.
pub fn restart(targets: &[String]) -> Result<(), String> {
    for id in targets {
        restart_one(id)?;
    }
    Ok(())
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

    const STATION: &str = r"USB\VID_03F0&PID_08BE\C1V5330JPY";
    const CODEC: &str = r"USB\VID_03F0&PID_0ABE\C1V5330JPY";
    const HUB: &str = r"USB\VID_05E3&PID_0608\7&1539591D&0&2";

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
}

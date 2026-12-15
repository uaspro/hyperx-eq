//! The hidden tray window: its message handler, the notification area icon and the low battery
//! notification.

use super::auto_slots::sync_auto_slots_hook;
use super::hotkeys::{dispatch_shortcut_async, reload_hotkeys};
use super::icon::{BatteryBar, TrayIconKey};
use super::menu::show_context_menu;
use super::{
    IDM_OPEN_UI, IDM_QUIT, IDM_STARTUP, IDM_TOGGLE_EQ, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, TIMER_RETRY_TRAY, TrayColor, WM_AUTO_SLOTS, WM_BATTERY_LOW,
    WM_QUIT_DAEMON, WM_RELOAD_HOTKEYS, WM_SHOW_UI, WM_STATUS_UPDATE, WM_TRAY_ICON,
    WindowContext, spawn_or_focus_ui,
};
use crate::battery::low_battery_message;
use crate::config::Config;
use crate::startup::{install_startup, is_startup_enabled, to_wide, uninstall_startup};
use crate::{log_error, log_info, log_warn};

use std::sync::atomic::Ordering;
use std::time::Instant;

use windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
use windows_sys::Win32::Foundation::{GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W, DEVICE_NOTIFY_WINDOW_HANDLE,
    DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, KillTimer, PostQuitMessage,
    RegisterDeviceNotificationW, WM_COMMAND, WM_DESTROY, WM_DEVICECHANGE, WM_HOTKEY,
    WM_LBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER,
};
use windows_sys::core::GUID;

pub(super) fn register_hid_device_notifications(hwnd: HWND) -> *mut core::ffi::c_void {
    let mut hid_guid = GUID::from_u128(0);
    unsafe { HidD_GetHidGuid(&mut hid_guid) };
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE,
        dbcc_reserved: 0,
        dbcc_classguid: hid_guid,
        dbcc_name: [0],
    };
    unsafe {
        RegisterDeviceNotificationW(
            hwnd as HANDLE,
            &filter as *const _ as *const _,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    }
}

pub(super) unsafe fn add_or_update_tray_icon(ctx: &WindowContext, msg: u32) -> bool {
    let (color, tip) = match ctx.shared.status.lock() {
        Ok(s) => (s.color, s.tooltip.clone()),
        Err(_) => (TrayColor::Gray, "HyperX EQ".to_string()),
    };
    // The battery bar shows only while the headset is connected.
    let battery = ctx.shared.daemon_state.lock().ok().and_then(|st| {
        st.battery
            .filter(|_| st.connection.audio_is_live())
            .map(|b| BatteryBar::of(b.percent, b.charging))
    });

    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = ctx.hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_ICON;
    nid.hIcon = ctx.icons.borrow_mut().get(TrayIconKey { color, battery });
    copy_wide(&mut nid.szTip, &tip);

    let actual_msg = if msg == NIM_MODIFY && !ctx.tray_added.load(Ordering::Relaxed) {
        NIM_ADD
    } else {
        msg
    };

    let ok = unsafe { Shell_NotifyIconW(actual_msg, &nid) };
    if ok != 0 {
        if actual_msg == NIM_ADD {
            ctx.tray_added.store(true, Ordering::Relaxed);
            unsafe { KillTimer(ctx.hwnd, TIMER_RETRY_TRAY) };
            log_info!(
                "System tray icon registered (hwnd={:p}, hIcon={:p})",
                nid.hWnd,
                nid.hIcon
            );
        }
        true
    } else {
        let err = unsafe { GetLastError() };
        if actual_msg == NIM_MODIFY && unsafe { Shell_NotifyIconW(NIM_ADD, &nid) } != 0 {
            ctx.tray_added.store(true, Ordering::Relaxed);
            return true;
        }
        log_warn!(
            "Shell_NotifyIconW(msg={actual_msg}) failed (err={err}, hIcon={:p}, hwnd={:p})",
            nid.hIcon,
            nid.hWnd
        );
        false
    }
}

pub(super) unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

/// Copy `text` into a fixed Win32 string buffer, cut to fit and always terminated.
fn copy_wide(dst: &mut [u16], text: &str) {
    let wide = to_wide(text);
    let len = wide.len().min(dst.len().saturating_sub(1));
    dst[..len].copy_from_slice(&wide[..len]);
    dst[len] = 0;
}

/// Show the Windows low-battery notification from the tray icon.
unsafe fn show_low_battery_notification(ctx: &WindowContext, percent: u8) {
    let minutes_left = ctx
        .shared
        .daemon_state
        .lock()
        .ok()
        .and_then(|st| st.battery_minutes_left);
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = ctx.hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_WARNING;
    copy_wide(&mut nid.szInfoTitle, "Headset battery is low");
    copy_wide(&mut nid.szInfo, &low_battery_message(percent, minutes_left));
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) } == 0 {
        log_warn!("Could not show the low battery notification (err={})", unsafe {
            GetLastError()
        });
    }
}

pub(super) unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowContext;
    if !ptr.is_null() {
        let ctx = unsafe { &*ptr };

        if msg == ctx.taskbar_created_msg && msg != 0 {
            ctx.tray_added.store(false, Ordering::Relaxed);
            unsafe { add_or_update_tray_icon(ctx, NIM_ADD) };
            return 0;
        }

        match msg {
            WM_TIMER if wparam == TIMER_RETRY_TRAY => {
                unsafe { add_or_update_tray_icon(ctx, NIM_ADD) };
                return 0;
            }
            WM_STATUS_UPDATE => {
                unsafe { add_or_update_tray_icon(ctx, NIM_MODIFY) };
                return 0;
            }
            WM_SHOW_UI => {
                spawn_or_focus_ui();
                return 0;
            }
            WM_QUIT_DAEMON => {
                unsafe { DestroyWindow(hwnd) };
                return 0;
            }
            WM_RELOAD_HOTKEYS => {
                reload_hotkeys(ctx);
                return 0;
            }
            WM_AUTO_SLOTS => {
                sync_auto_slots_hook(ctx);
                return 0;
            }
            WM_BATTERY_LOW => {
                unsafe { show_low_battery_notification(ctx, wparam as u8) };
                return 0;
            }
            WM_HOTKEY => {
                let hotkey_id = wparam as i32;
                let action = ctx
                    .hotkeys
                    .lock()
                    .ok()
                    .and_then(|mut mgr| mgr.handle_hotkey(hotkey_id, Instant::now()));
                if let Some(action) = action {
                    dispatch_shortcut_async(&ctx.shared, action);
                }
                return 0;
            }
            WM_DEVICECHANGE => {
                ctx.shared.wake();
                return 1;
            }
            WM_POWERBROADCAST => {
                if wparam == PBT_APMRESUMEAUTOMATIC || wparam == PBT_APMRESUMESUSPEND {
                    log_info!("System resumed from sleep; checking the headset shortly");
                    *ctx.shared.resumed_at.lock().unwrap() = Some(Instant::now());
                    ctx.shared.wake();
                }
                return 1;
            }
            WM_TRAY_ICON => {
                let mouse_msg = (lparam as u32) & 0xFFFF;
                if mouse_msg == WM_LBUTTONUP {
                    spawn_or_focus_ui();
                } else if mouse_msg == WM_RBUTTONUP {
                    unsafe { show_context_menu(ctx) };
                }
                return 0;
            }
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                match id {
                    IDM_OPEN_UI => spawn_or_focus_ui(),
                    IDM_TOGGLE_EQ => {
                        let mut cfg = ctx
                            .shared
                            .daemon_state
                            .lock()
                            .map(|s| s.config.clone())
                            .unwrap_or_else(|_| Config::load_or_create().unwrap_or_default());
                        cfg.enabled = !cfg.enabled;
                        if let Err(e) = cfg.save() {
                            log_error!("Failed to save EQ toggle: {e}");
                        } else {
                            log_info!("Tray toggled EQ enabled={}", cfg.enabled);
                            if let Ok(mut st) = ctx.shared.daemon_state.lock() {
                                st.config = cfg;
                            }
                            ctx.shared.wake();
                        }
                    }
                    IDM_STARTUP => {
                        if is_startup_enabled() {
                            if let Err(e) = uninstall_startup() {
                                log_error!("Failed to remove startup entry: {e}");
                            } else {
                                log_info!("Removed Windows startup entry");
                            }
                        } else {
                            match install_startup() {
                                Ok(cmd) => log_info!("Installed Windows startup entry: {cmd}"),
                                Err(e) => log_error!("Failed to install startup entry: {e}"),
                            }
                        }
                    }
                    IDM_QUIT => {
                        unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                return 0;
            }
            WM_DESTROY => {
                if let Ok(mut mgr) = ctx.hotkeys.lock() {
                    mgr.unregister_all();
                }
                unsafe { PostQuitMessage(0) };
                return 0;
            }
            _ => {}
        }
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

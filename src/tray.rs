//! Native Win32 system tray icon, USB hotplug & power-resume listener, local IPC server,
//! and zero-CPU HID monitor (sole HID owner).

use crate::autoswitch::{self, ForegroundHook, Inbox, SlotView};
use crate::battery::{BatteryWatch, Reading, format_time_left, low_battery_message};
use crate::buttons::{
    ButtonProtocolError, StationButtonTable, hardware_remap_status, load_button_backup,
    read_station_assignments, restore_all_station_keys, restore_station_key,
    write_station_assignments,
};
use crate::config::{
    Config, StationLightingConfig, import_preset_from_ngenuity, ngenuity_preferences_path,
};
use crate::engine::{
    AudioChange, EngineError, MicrophoneChange, query_battery, query_device_info, read_live_audio,
    set_audio,
};
use crate::hid::{HidDevice, HidError, WaitEvent};
use crate::indicators::{CueEvent, IndicatorController, LOW_BATTERY_THRESHOLD};
use crate::ipc::{
    BatteryInfoDto, ConnectionState, DaemonState, IpcRequest, IpcResponse, MicrophoneState,
    OnboardProfilesState, StationButtonsState, serve_pipe, wake_pipe_for_shutdown,
};
use crate::profiles::{PendingSlotWrite, ProfileSyncController};
use crate::protocol::{
    BatteryInfo, CHAT_MIX_CENTER, CHAT_MIX_MAX, CHAT_MIX_MIN, GENERAL_KEY_RECORD_LEN,
    GenericAudioSettings, MicrophoneSettings, Notification, ONBOARD_EQ_SLOT_COUNT, PromptSoundMode,
    STATION_BUTTON_COUNT, format_chat_mix_raw, playback_volume_raw_to_percent,
};
use crate::shortcuts::{
    HotkeyManager, ShortcutAction, ShortcutsRuntimeState, Win32HotkeyBackend,
};
use crate::startup::{install_startup, is_startup_enabled, to_wide, uninstall_startup};
use crate::{log_error, log_info, log_warn};

use std::cell::RefCell;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, GetDC, HBITMAP, ReleaseDC,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DBT_DEVTYP_DEVICEINTERFACE,
    DEV_BROADCAST_DEVICEINTERFACE_W, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, HICON, ICONINFO, KillTimer, MB_ICONWARNING, MB_OK, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterDeviceNotificationW, RegisterWindowMessageW,
    SW_RESTORE, SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
    UnregisterDeviceNotification, WM_APP, WM_COMMAND, WM_DESTROY, WM_DEVICECHANGE, WM_HOTKEY,
    WM_LBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows_sys::core::GUID;

const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_STATUS_UPDATE: u32 = WM_APP + 2;
const WM_SHOW_UI: u32 = WM_APP + 3;
const WM_QUIT_DAEMON: u32 = WM_APP + 4;
const WM_RELOAD_HOTKEYS: u32 = WM_APP + 5;
/// Show the low-battery notification; `wParam` is the charge in percent.
const WM_BATTERY_LOW: u32 = WM_APP + 6;
/// `[auto_slots]` changed: add or remove the per-game slots foreground hook.
const WM_AUTO_SLOTS: u32 = WM_APP + 7;
const TIMER_RETRY_TRAY: usize = 1;

const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
/// After the PC wakes, the station re-enumerates; querying it right away can leave it unresponsive.
const RESUME_SETTLE: Duration = Duration::from_secs(4);
/// Consecutive unanswered queries before the window offers to restart the station.
const NOT_RESPONDING_AFTER: u32 = 3;
/// Upper bound on how long the daemon lets go of the station for a restart.
const PAUSE_LIMIT: Duration = Duration::from_secs(120);
const AUDIO_START_LIMIT: Duration = Duration::from_secs(4);
const AUDIO_REPLY_LIMIT: Duration = Duration::from_secs(8);
const PBT_APMRESUMESUSPEND: usize = 0x0007;

const IDM_STATUS: usize = 1001;
const IDM_OPEN_UI: usize = 1002;
const IDM_TOGGLE_EQ: usize = 1003;
const IDM_STARTUP: usize = 1005;
const IDM_QUIT: usize = 1008;
const IDM_MICROPHONE: usize = 1009;
const IDM_SLOT_1: usize = 1010;
const IDM_SLOT_2: usize = 1011;
const IDM_SLOT_3: usize = 1012;
const IDM_SHOW_BATTERY: usize = 1014;
const PROFILE_OP_REPLY_LIMIT: Duration = Duration::from_secs(12);
const BUTTON_OP_REPLY_LIMIT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayColor {
    Green, // Headset connected & EQ active
    Amber, // Base station connected, headset sleeping or EQ bypassed
    Gray,  // Disconnected
    Red,   // Error
}

#[derive(Debug, Clone)]
struct MonitorStatus {
    color: TrayColor,
    headline: String,
    tooltip: String,
}

impl MonitorStatus {
    fn initial(cfg: &Config) -> Self {
        Self {
            color: TrayColor::Gray,
            headline: "Searching for HyperX Cloud Alpha 2...".to_string(),
            tooltip: format!("HyperX EQ — Starting ({})", cfg.preset_name),
        }
    }
}

struct SharedState {
    status: Mutex<MonitorStatus>,
    daemon_state: Mutex<DaemonState>,
    stop_flag: Arc<AtomicBool>,
    force_reapply: AtomicBool,
    next_audio_id: AtomicU64,
    pending_audio: Mutex<Option<PendingAudio>>,
    next_profile_id: AtomicU64,
    pending_profile: Mutex<Option<PendingProfileOp>>,
    next_battery_cue_id: AtomicU64,
    pending_battery_cue: Mutex<Option<PendingBatteryCue>>,
    /// Latest cue the app asked to preview on the station; played once, never replayed.
    pending_preview: Mutex<Option<CueEvent>>,
    next_button_id: AtomicU64,
    pending_button: Mutex<Option<PendingButtonOp>>,
    /// Deferred per-slot curve edits (preserved across headset sleep until applied to that slot).
    deferred_slot_writes: Mutex<[Option<PendingSlotWrite>; ONBOARD_EQ_SLOT_COUNT]>,
    /// Explicit slot selection requested via `UpdateConfig` when `onboard_slot` changed.
    explicit_select_slot: Mutex<Option<u8>>,
    /// When the system last resumed, until the settle time has passed.
    resumed_at: Mutex<Option<Instant>>,
    /// Set while the window restarts the station; the daemon closes its handle until then.
    paused_until: Mutex<Option<Instant>>,
    /// True once the monitor has closed its handle for a pause.
    released: AtomicBool,
    /// Prevents overlapping global-shortcut worker dispatches from firing double actions.
    shortcut_in_flight: AtomicBool,
    /// Low-battery notification and time-left estimate, fed by every battery reading.
    battery_watch: Mutex<BatteryWatch>,
    wake_event: usize, // Win32 HANDLE stored as usize for Send+Sync
}

#[derive(Debug, Clone)]
enum ProfileOp {
    SelectSlot {
        slot: u8,
    },
    WriteSlot {
        slot: u8,
        name: String,
        gains_db: [f32; 10],
        activate: bool,
        force: bool,
    },
    RestoreBackup,
}

struct PendingProfileOp {
    id: u64,
    op: ProfileOp,
    start_before: Instant,
    reply: mpsc::Sender<IpcResponse>,
}

struct PendingAudio {
    id: u64,
    change: AudioChange,
    microphone_session: Option<u64>,
    start_before: Instant,
    reply: mpsc::Sender<IpcResponse>,
}

struct PendingBatteryCue {
    id: u64,
    start_before: Instant,
    reply: mpsc::Sender<IpcResponse>,
}

#[derive(Debug, Clone)]
enum ButtonOp {
    Write {
        records: Vec<[u8; GENERAL_KEY_RECORD_LEN]>,
    },
    RestoreKey {
        key: u8,
        factory: bool,
    },
    RestoreAll {
        factory: bool,
    },
    Refresh,
}

struct PendingButtonOp {
    id: u64,
    op: ButtonOp,
    start_before: Instant,
    reply: mpsc::Sender<IpcResponse>,
}

impl SharedState {
    fn wake(&self) {
        unsafe { SetEvent(self.wake_event as HANDLE) };
    }
}

struct WindowContext {
    shared: Arc<SharedState>,
    hwnd: HWND,
    /// Only the window thread touches the icons.
    icons: RefCell<TrayIcons>,
    taskbar_created_msg: u32,
    dev_notify: *mut core::ffi::c_void,
    tray_added: AtomicBool,
    hotkeys: Mutex<HotkeyManager<Win32HotkeyBackend>>,
    /// Foreground changes for the per-game slots worker; `None` if it could not start.
    auto_inbox: Option<Arc<Inbox>>,
    /// Installed only while per-game slots are on and have rules.
    auto_hook: RefCell<Option<ForegroundHook>>,
}

impl TrayColor {
    fn badge_rgb(self) -> (u8, u8, u8) {
        match self {
            TrayColor::Green => (0x22, 0xC5, 0x5E), // emerald green
            TrayColor::Amber => (0xF5, 0x9E, 0x0B), // warm amber
            TrayColor::Gray => (0x94, 0xA3, 0xB8),  // slate gray
            TrayColor::Red => (0xEF, 0x44, 0x44),   // alert red
        }
    }
}

/// Battery bar along the bottom of the tray icon, in 10 % steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BatteryBar {
    /// Filled tenths; at least one while any charge is left.
    tenths: u8,
    low: bool,
    charging: bool,
}

impl BatteryBar {
    fn of(percent: u8, charging: bool) -> Self {
        let percent = percent.min(100);
        Self {
            tenths: if percent == 0 { 0 } else { ((percent + 5) / 10).max(1) },
            low: !charging && percent < LOW_BATTERY_THRESHOLD,
            charging,
        }
    }
}

/// What the tray icon shows: the status dot and, while the headset is connected, its battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrayIconKey {
    color: TrayColor,
    battery: Option<BatteryBar>,
}

/// Tray icons made so far; each one is made the first time it is shown.
#[derive(Default)]
struct TrayIcons {
    made: Vec<(TrayIconKey, HICON)>,
}

impl TrayIcons {
    fn get(&mut self, key: TrayIconKey) -> HICON {
        if let Some(&(_, icon)) = self.made.iter().find(|(k, _)| *k == key) {
            return icon;
        }
        let icon = make_tray_icon(key);
        if !icon.is_null() {
            self.made.push((key, icon));
        }
        icon
    }
}

impl Drop for TrayIcons {
    fn drop(&mut self) {
        for &(_, icon) in &self.made {
            unsafe { DestroyIcon(icon) };
        }
    }
}

/// Run the Win32 system tray daemon + zero-CPU background HID monitor + Named Pipe IPC server.
pub fn run_tray_app(initial_config: Config, open_ui_on_start: bool) -> Result<(), String> {
    let wake_event = unsafe { CreateEventW(null(), 0, 0, null()) };
    if wake_event.is_null() {
        return Err("Failed to create Win32 wake event".to_string());
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let initial_daemon_state = DaemonState {
        connection: ConnectionState::Disconnected,
        serial: None,
        mcu_fw: None,
        headset_fw: None,
        battery: None,
        battery_minutes_left: None,
        playback_volume: None,
        playback_muted: None,
        chat_mix_level: None,
        microphone: None,
        prompt_mode: Some(initial_config.prompt_mode),
        led_brightness: None,
        startup_enabled: is_startup_enabled(),
        config: initial_config.clone(),
        syncing: false,
        last_message: "Searching for headset...".to_string(),
        last_sync_unix_seconds: None,
        station_reads: 0,
        onboard_profiles: Some(OnboardProfilesState::unknown()),
        shortcuts: Some(ShortcutsRuntimeState::default()),
        station_buttons: None,
    };

    let shared = Arc::new(SharedState {
        status: Mutex::new(MonitorStatus::initial(&initial_config)),
        daemon_state: Mutex::new(initial_daemon_state),
        stop_flag: Arc::clone(&stop_flag),
        force_reapply: AtomicBool::new(false),
        next_audio_id: AtomicU64::new(1),
        pending_audio: Mutex::new(None),
        next_profile_id: AtomicU64::new(1),
        pending_profile: Mutex::new(None),
        next_battery_cue_id: AtomicU64::new(1),
        pending_battery_cue: Mutex::new(None),
        pending_preview: Mutex::new(None),
        next_button_id: AtomicU64::new(1),
        pending_button: Mutex::new(None),
        deferred_slot_writes: Mutex::new([None, None, None]),
        explicit_select_slot: Mutex::new(None),
        resumed_at: Mutex::new(None),
        paused_until: Mutex::new(None),
        released: AtomicBool::new(false),
        shortcut_in_flight: AtomicBool::new(false),
        battery_watch: Mutex::new(BatteryWatch::default()),
        wake_event: wake_event as usize,
    });

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(null()) };
    let class_name = to_wide("HyperXEQTrayWindowClass");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe { RegisterClassW(&wc) };

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            to_wide("HyperX EQ Tray").as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        unsafe { CloseHandle(wake_event) };
        return Err("CreateWindowExW failed".to_string());
    }

    let dev_notify = register_hid_device_notifications(hwnd);
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr()) };

    // Per-game slots: a worker that sleeps until the foreground hook or a watched app's exit
    // wakes it, and switches through the same SelectSlot path as a tray click.
    let auto_inbox = Inbox::new();
    if let Some(inbox) = &auto_inbox {
        let (inbox, auto_shared) = (Arc::clone(inbox), Arc::clone(&shared));
        thread::spawn(move || {
            autoswitch::run(
                &inbox,
                || auto_slot_view(&auto_shared),
                |slot| {
                    auto_select_slot(&auto_shared, slot);
                },
            )
        });
    } else {
        log_warn!("Per-game slots are unavailable: could not create their wake event");
    }

    let ctx = Box::new(WindowContext {
        shared: Arc::clone(&shared),
        hwnd,
        icons: RefCell::new(TrayIcons::default()),
        taskbar_created_msg,
        dev_notify,
        tray_added: AtomicBool::new(false),
        hotkeys: Mutex::new(HotkeyManager::new(Win32HotkeyBackend::new(hwnd))),
        auto_inbox,
        auto_hook: RefCell::new(None),
    });
    let ctx_ptr = Box::into_raw(ctx);
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize) };

    unsafe {
        reload_hotkeys(&*ctx_ptr);
        sync_auto_slots_hook(&*ctx_ptr);
        if !add_or_update_tray_icon(&*ctx_ptr, NIM_ADD) {
            SetTimer(hwnd, TIMER_RETRY_TRAY, 2_000, None);
        }
    }

    let hwnd_usize = hwnd as usize;

    // Dedicated background HID monitor thread
    let worker_shared = Arc::clone(&shared);
    let worker = thread::spawn(move || {
        monitor_loop(worker_shared, hwnd_usize);
    });

    // Dedicated Named Pipe IPC server thread for on-demand `--ui` window & Start Menu activation
    let ipc_shared = Arc::clone(&shared);
    let ipc_stop = Arc::clone(&stop_flag);
    let ipc_thread = thread::spawn(move || {
        serve_pipe(ipc_stop, move |req| {
            handle_ipc_request(&ipc_shared, hwnd_usize, req)
        });
    });

    log_info!("HyperX EQ tray daemon started");
    if open_ui_on_start {
        spawn_or_focus_ui();
    }

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    stop_flag.store(true, Ordering::SeqCst);
    shared.wake();
    wake_pipe_for_shutdown();
    let _ = worker.join();
    let _ = ipc_thread.join();

    unsafe {
        let ctx_box = Box::from_raw(ctx_ptr);
        // Not joined: a switch it may still be waiting on was rejected when the monitor stopped.
        ctx_box.auto_hook.borrow_mut().take();
        if let Some(inbox) = &ctx_box.auto_inbox {
            inbox.stop();
        }
        if let Ok(mut mgr) = ctx_box.hotkeys.lock() {
            mgr.unregister_all();
        }
        remove_tray_icon(ctx_box.hwnd);
        if !ctx_box.dev_notify.is_null() {
            UnregisterDeviceNotification(ctx_box.dev_notify);
        }
        CloseHandle(wake_event);
    }

    log_info!("HyperX EQ tray daemon exited cleanly");
    Ok(())
}

fn handle_ipc_request(
    shared: &Arc<SharedState>,
    hwnd_usize: usize,
    req: IpcRequest,
) -> IpcResponse {
    match req {
        IpcRequest::GetState => {
            let mut st = shared
                .daemon_state
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| DaemonState {
                    connection: ConnectionState::Error,
                    serial: None,
                    mcu_fw: None,
                    headset_fw: None,
                    battery: None,
                    battery_minutes_left: None,
                    playback_volume: None,
                    playback_muted: None,
                    chat_mix_level: None,
                    microphone: None,
                    prompt_mode: None,
                    led_brightness: None,
                    startup_enabled: is_startup_enabled(),
                    config: Config::default(),
                    syncing: false,
                    last_message: "State lock error".to_string(),
                    last_sync_unix_seconds: None,
                    station_reads: 0,
                    onboard_profiles: None,
                    shortcuts: None,
                    station_buttons: None,
                });
            st.startup_enabled = is_startup_enabled();
            IpcResponse::State(Box::new(st))
        }
        IpcRequest::UpdateConfig { mut config, force } => {
            config.shortcuts = config.shortcuts.sanitized();
            let (deferred_writes, explicit_slot, shortcuts_changed, auto_slots_changed) =
                if let Ok(st) = shared.daemon_state.lock() {
                    let sc_changed = st.config.shortcuts != config.shortcuts;
                    let auto_changed = st.config.auto_slots != config.auto_slots;
                    let (writes, slot) = reconcile_update_config(
                        &st.config,
                        st.onboard_profiles.as_ref(),
                        &mut config,
                        force,
                    );
                    (writes, slot, sc_changed, auto_changed)
                } else {
                    (Vec::new(), None, false, false)
                };

            if let Err(e) = config.save() {
                return IpcResponse::Error(e);
            }
            if !deferred_writes.is_empty()
                && let Ok(mut guard) = shared.deferred_slot_writes.lock()
            {
                for w in deferred_writes {
                    if (1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&w.slot) {
                        let idx = w.slot as usize - 1;
                        guard[idx] = Some(w);
                    }
                }
            }
            if let Some(slot) = explicit_slot {
                *shared.explicit_select_slot.lock().unwrap() = Some(slot);
            }
            if let Ok(mut st) = shared.daemon_state.lock() {
                // Keep active_cue color synchronized with config color edits immediately.
                if let Some(profiles) = &mut st.onboard_profiles
                    && let Some(cue) = &mut profiles.active_cue
                {
                    cue.color = config.slot_color(cue.slot);
                }
                st.config = *config;
                st.syncing = true;
            }
            if force {
                shared.force_reapply.store(true, Ordering::Release);
            }
            if shortcuts_changed && hwnd_usize != 0 {
                unsafe { PostMessageW(hwnd_usize as HWND, WM_RELOAD_HOTKEYS, 0, 0) };
            }
            if auto_slots_changed && hwnd_usize != 0 {
                unsafe { PostMessageW(hwnd_usize as HWND, WM_AUTO_SLOTS, 0, 0) };
            }
            shared.wake();
            let st = shared.daemon_state.lock().unwrap().clone();
            IpcResponse::State(Box::new(st))
        }
        IpcRequest::SelectSlot { slot } => {
            request_profile_op(shared, ProfileOp::SelectSlot { slot })
        }
        IpcRequest::WriteSlot {
            slot,
            name,
            gains_db,
            activate,
            force,
        } => request_profile_op(
            shared,
            ProfileOp::WriteSlot {
                slot,
                name,
                gains_db,
                activate,
                force,
            },
        ),
        IpcRequest::RestoreOnboardBackup => request_profile_op(shared, ProfileOp::RestoreBackup),
        IpcRequest::PreviewCue { cue } => request_preview_cue(shared, cue),
        IpcRequest::WriteStationButtons { records } => {
            request_button_op(shared, ButtonOp::Write { records })
        }
        IpcRequest::RestoreStationKey { key, factory } => {
            request_button_op(shared, ButtonOp::RestoreKey { key, factory })
        }
        IpcRequest::RestoreAllStationKeys { factory } => {
            request_button_op(shared, ButtonOp::RestoreAll { factory })
        }
        IpcRequest::RefreshStationButtons => request_button_op(shared, ButtonOp::Refresh),
        IpcRequest::SetAudio {
            change,
            microphone_session,
        } => request_audio_change(shared, change, microphone_session),
        IpcRequest::PauseStation { paused } => {
            if paused {
                shared.released.store(false, Ordering::Release);
                *shared.paused_until.lock().unwrap() = Some(Instant::now() + PAUSE_LIMIT);
                shared.wake();
                // Windows cannot restart the station while this process still holds it open.
                let deadline = Instant::now() + Duration::from_secs(4);
                while !shared.released.load(Ordering::Acquire) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(50));
                }
                if !shared.released.load(Ordering::Acquire) {
                    *shared.paused_until.lock().unwrap() = None;
                    shared.wake();
                    return IpcResponse::Error(
                        "The app could not release the base station for restart".to_owned(),
                    );
                }
            } else {
                let mut until = shared.paused_until.lock().unwrap();
                let was_paused = until.take().is_some();
                drop(until);
                shared.released.store(false, Ordering::Release);
                if was_paused {
                    *shared.resumed_at.lock().unwrap() = Some(Instant::now());
                }
                shared.wake();
            }
            let st = shared.daemon_state.lock().unwrap().clone();
            IpcResponse::State(Box::new(st))
        }
        IpcRequest::SetStartup { enabled } => {
            let res = if enabled {
                install_startup().map(|_| "Enabled Windows login startup".to_string())
            } else {
                uninstall_startup().map(|()| "Disabled Windows login startup".to_string())
            };
            if let Ok(mut st) = shared.daemon_state.lock() {
                st.startup_enabled = is_startup_enabled();
            }
            match res {
                Ok(msg) => IpcResponse::Ok(msg),
                Err(e) => IpcResponse::Error(e),
            }
        }
        IpcRequest::ImportNgenuity { preset_name } => {
            let path = ngenuity_preferences_path();
            match import_preset_from_ngenuity(&path, &preset_name) {
                Ok(gains) => {
                    let mut cfg = shared
                        .daemon_state
                        .lock()
                        .map(|g| g.config.clone())
                        .unwrap_or_default();
                    let target_slot = cfg.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
                    cfg.set_slot_curve(target_slot, &preset_name, gains);
                    cfg.enabled = true;
                    if let Err(e) = cfg.save() {
                        return IpcResponse::Error(e);
                    }
                    if let Ok(mut guard) = shared.deferred_slot_writes.lock() {
                        guard[target_slot as usize - 1] = Some(PendingSlotWrite {
                            slot: target_slot,
                            name: preset_name.clone(),
                            gains_db: gains,
                            force: false,
                        });
                    }
                    if let Ok(mut st) = shared.daemon_state.lock() {
                        st.config = cfg;
                        st.syncing = true;
                    }
                    shared.wake();
                    IpcResponse::Ok(format!(
                        "Imported `{preset_name}` from NGENUITY into Slot {target_slot}"
                    ))
                }
                Err(e) => IpcResponse::Error(e),
            }
        }
        IpcRequest::ShowUi => {
            unsafe { PostMessageW(hwnd_usize as HWND, WM_SHOW_UI, 0, 0) };
            IpcResponse::Ok("Opening UI".to_string())
        }
        IpcRequest::QuitDaemon => {
            unsafe { PostMessageW(hwnd_usize as HWND, WM_QUIT_DAEMON, 0, 0) };
            IpcResponse::Ok("Shutting down".to_string())
        }
    }
}

fn request_audio_change(
    shared: &SharedState,
    change: AudioChange,
    microphone_session: Option<u64>,
) -> IpcResponse {
    if let Err(e) = change.validate() {
        return IpcResponse::Error(e.to_string());
    }
    if shared.paused_until.lock().unwrap().is_some() {
        return IpcResponse::Error("The base station is restarting".to_owned());
    }
    if let Err(message) = audio_request_is_current(shared, change, microphone_session) {
        return IpcResponse::Error(message.to_owned());
    }
    let id = shared.next_audio_id.fetch_add(1, Ordering::Relaxed);
    let (reply, result) = mpsc::channel();
    let replaced = shared.pending_audio.lock().unwrap().replace(PendingAudio {
        id,
        change,
        microphone_session,
        start_before: Instant::now() + AUDIO_START_LIMIT,
        reply,
    });
    if let Some(old) = replaced {
        let _ = old
            .reply
            .send(IpcResponse::Error("Superseded by a newer audio request".to_owned()));
    }
    shared.wake();
    match result.recv_timeout(AUDIO_REPLY_LIMIT) {
        Ok(resp) => resp,
        Err(_) => {
            // Never allow a timed-out request to replay later.
            let mut slot = shared.pending_audio.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.id == id) {
                *slot = None;
            }
            IpcResponse::Error("The app could not confirm the headset audio change".to_owned())
        }
    }
}

fn audio_request_is_current(
    shared: &SharedState,
    change: AudioChange,
    microphone_session: Option<u64>,
) -> Result<(), &'static str> {
    let st = shared.daemon_state.lock().unwrap();
    if !st.connection.audio_is_live() {
        return Err("The headset is not connected");
    }
    if matches!(change, AudioChange::Microphone(_))
        && st
            .live_microphone()
            .is_none_or(|mic| Some(mic.session) != microphone_session)
    {
        return Err("Microphone status changed. Wait for it to refresh and try again.");
    }
    Ok(())
}

fn reconcile_update_config(
    prev: &Config,
    onboard: Option<&OnboardProfilesState>,
    config: &mut Config,
    force: bool,
) -> (Vec<PendingSlotWrite>, Option<u8>) {
    let mut deferred_writes: Vec<PendingSlotWrite> = Vec::new();
    let mut explicit_slot: Option<u8> = None;
    let slot_changed_by_caller = config.onboard_slot != prev.onboard_slot;
    let top_level_gains_changed = !slot_changed_by_caller && config.gains_db != prev.gains_db;
    let caller_slot = config.onboard_slot;

    // Queue targeted flash writes ONLY for slots whose desired curves actually changed by the caller.
    for idx in 1..=ONBOARD_EQ_SLOT_COUNT as u8 {
        let prev_gains = prev.slot_desired_gains(idx);
        let next_gains = config.slot_desired_gains(idx);
        if idx == caller_slot && top_level_gains_changed {
            let name = config.preset_name.clone();
            let gains = config.gains_db;
            config.set_slot_curve(idx, &name, gains);
            deferred_writes.push(PendingSlotWrite {
                slot: idx,
                name,
                gains_db: gains,
                force,
            });
        } else if let Some(gains) = next_gains
            && prev_gains != Some(gains)
        {
            let name = config.slot_name(idx);
            config.set_slot_curve(idx, &name, gains);
            deferred_writes.push(PendingSlotWrite {
                slot: idx,
                name,
                gains_db: gains,
                force,
            });
        }
    }

    // Prevent clipping changes the bytes written for every stored curve, not the curves
    // themselves. Slots whose bytes already match are skipped when the write runs.
    if config.prevent_clipping != prev.prevent_clipping {
        for idx in 1..=ONBOARD_EQ_SLOT_COUNT as u8 {
            // A bypassed slot plays flat; it gets the new bytes when EQ is turned back on.
            let bypassed = !config.enabled && idx == config.onboard_slot;
            if bypassed || deferred_writes.iter().any(|w| w.slot == idx) {
                continue;
            }
            if let Some(gains) = config.slot_desired_gains(idx) {
                deferred_writes.push(PendingSlotWrite {
                    slot: idx,
                    name: config.slot_name(idx),
                    gains_db: gains,
                    force,
                });
            }
        }
    }

    // An unrelated save (lighting, prompt mode, chat mix, etc.) must never silently
    // reverse a newer physical station slot in follow mode.
    if !slot_changed_by_caller
        && !config.lock_active_profile
        && let Some(confirmed) = onboard.and_then(|p| p.confirmed_active_slot)
        && confirmed != config.onboard_slot
    {
        let hw_gains = onboard.and_then(|p| p.slots[confirmed as usize - 1].hardware_gains_db);
        config.select_active_slot(confirmed, hw_gains);
    } else if slot_changed_by_caller {
        explicit_slot = Some(config.onboard_slot);
    }

    (deferred_writes, explicit_slot)
}

fn request_profile_op(shared: &SharedState, op: ProfileOp) -> IpcResponse {
    if shared.paused_until.lock().unwrap().is_some() {
        return IpcResponse::Error("The base station is restarting".to_owned());
    }
    match &op {
        ProfileOp::SelectSlot { slot } => {
            if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(slot) {
                return IpcResponse::Error(format!(
                    "Invalid onboard EQ slot index: {slot} (expected 1..=3)"
                ));
            }
            if !shared
                .daemon_state
                .lock()
                .unwrap()
                .connection
                .audio_is_live()
            {
                return IpcResponse::Error("The headset is not connected".to_owned());
            }
        }
        ProfileOp::WriteSlot {
            slot,
            name,
            gains_db,
            activate,
            force,
        } => {
            if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(slot) {
                return IpcResponse::Error(format!(
                    "Invalid onboard EQ slot index: {slot} (expected 1..=3)"
                ));
            }
            let live = shared
                .daemon_state
                .lock()
                .unwrap()
                .connection
                .audio_is_live();
            if !live {
                // Deferred edit while sleeping/offline: persist and bind strictly to `slot`.
                let mut cfg = shared.daemon_state.lock().unwrap().config.clone();
                cfg.set_slot_curve(*slot, name, *gains_db);
                if *activate {
                    cfg.enabled = true;
                }
                if let Err(e) = cfg.save() {
                    return IpcResponse::Error(e);
                }
                if let Ok(mut guard) = shared.deferred_slot_writes.lock() {
                    guard[*slot as usize - 1] = Some(PendingSlotWrite {
                        slot: *slot,
                        name: name.clone(),
                        gains_db: *gains_db,
                        force: *force,
                    });
                }
                let mut st = shared.daemon_state.lock().unwrap();
                st.config = cfg;
                if let Some(profiles) = &mut st.onboard_profiles {
                    profiles.slots[*slot as usize - 1].status = crate::ipc::SlotSyncStatus::Pending;
                }
                let snapshot = st.clone();
                drop(st);
                shared.wake();
                return IpcResponse::State(Box::new(snapshot));
            }
        }
        ProfileOp::RestoreBackup => {
            if !shared
                .daemon_state
                .lock()
                .unwrap()
                .connection
                .audio_is_live()
            {
                return IpcResponse::Error(
                    "Connect the headset to restore its onboard EQ backup".to_owned(),
                );
            }
        }
    }

    let id = shared.next_profile_id.fetch_add(1, Ordering::Relaxed);
    let (reply, result) = mpsc::channel();
    let replaced = shared.pending_profile.lock().unwrap().replace(PendingProfileOp {
        id,
        op,
        start_before: Instant::now() + AUDIO_START_LIMIT,
        reply,
    });
    if let Some(old) = replaced {
        let _ = old.reply.send(IpcResponse::Error(
            "Superseded by a newer profile request".to_owned(),
        ));
    }
    shared.wake();
    match result.recv_timeout(PROFILE_OP_REPLY_LIMIT) {
        Ok(resp) => resp,
        Err(_) => {
            let mut slot = shared.pending_profile.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.id == id) {
                *slot = None;
            }
            IpcResponse::Error("The app could not confirm the onboard profile change".to_owned())
        }
    }
}

fn reject_pending_profile(shared: &SharedState, message: &str) {
    if let Some(pending) = shared.pending_profile.lock().unwrap().take() {
        let _ = pending.reply.send(IpcResponse::Error(message.to_owned()));
    }
}

fn reject_pending_battery_cue(shared: &SharedState, message: &str) {
    if let Some(pending) = shared.pending_battery_cue.lock().unwrap().take() {
        let _ = pending.reply.send(IpcResponse::Error(message.to_owned()));
    }
}

fn reject_pending_button(shared: &SharedState, message: &str) {
    if let Some(pending) = shared.pending_button.lock().unwrap().take() {
        let _ = pending.reply.send(IpcResponse::Error(message.to_owned()));
    }
}

fn station_is_connected(conn: ConnectionState) -> bool {
    matches!(
        conn,
        ConnectionState::Active | ConnectionState::Bypassed | ConnectionState::HeadsetSleeping
    )
}

fn request_button_op(shared: &SharedState, op: ButtonOp) -> IpcResponse {
    if shared.paused_until.lock().unwrap().is_some() {
        return IpcResponse::Error("The base station is restarting".to_owned());
    }
    match &op {
        ButtonOp::Write { records } => {
            if let Err(e) = StationButtonTable::from_raw_records(records.clone()).validate() {
                return IpcResponse::Error(e.to_string());
            }
        }
        ButtonOp::RestoreKey { key, .. } => {
            if !(1..=STATION_BUTTON_COUNT as u8).contains(key) {
                return IpcResponse::Error(format!(
                    "Invalid station key number: {key} (expected 1..=6)"
                ));
            }
        }
        ButtonOp::RestoreAll { .. } | ButtonOp::Refresh => {}
    }
    {
        let st = shared.daemon_state.lock().unwrap();
        if !station_is_connected(st.connection) {
            return IpcResponse::Error(
                "Connect the base station to manage onboard station keys".to_owned(),
            );
        }
        if !matches!(op, ButtonOp::Refresh) {
            let status = hardware_remap_status(st.mcu_fw);
            if !status.is_supported() {
                return IpcResponse::Error(status.summary());
            }
        }
    }

    let id = shared.next_button_id.fetch_add(1, Ordering::Relaxed);
    let (reply, result) = mpsc::channel();
    let replaced = shared.pending_button.lock().unwrap().replace(PendingButtonOp {
        id,
        op,
        start_before: Instant::now() + AUDIO_START_LIMIT,
        reply,
    });
    if let Some(old) = replaced {
        let _ = old.reply.send(IpcResponse::Error(
            "Superseded by a newer station button request".to_owned(),
        ));
    }
    shared.wake();
    match result.recv_timeout(BUTTON_OP_REPLY_LIMIT) {
        Ok(resp) => resp,
        Err(_) => {
            let mut slot = shared.pending_button.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.id == id) {
                *slot = None;
            }
            IpcResponse::Error(
                "The app could not confirm the station button change".to_owned(),
            )
        }
    }
}

fn read_station_buttons_state(
    dev: &mut HidDevice,
    info: &crate::protocol::DeviceInfo,
    backup_dir: &std::path::Path,
) -> Result<StationButtonsState, ButtonProtocolError> {
    let status = hardware_remap_status(Some(info.mcu_fw));
    if !status.is_supported() {
        return Ok(StationButtonsState {
            supported: false,
            records: Vec::new(),
            backup: None,
            error: Some(status.summary()),
        });
    }
    let backup = load_button_backup(backup_dir, &info.serial)
        .ok()
        .flatten()
        .map(|b| b.info());
    match read_station_assignments(dev, Some(info.mcu_fw)) {
        Ok(table) => Ok(StationButtonsState {
            supported: true,
            records: table.to_raw_records(),
            backup,
            error: None,
        }),
        Err(ButtonProtocolError::Disconnected) => Err(ButtonProtocolError::Disconnected),
        Err(e) => {
            log_warn!("Failed to read station button assignments: {e}");
            Ok(StationButtonsState {
                supported: true,
                records: Vec::new(),
                backup,
                error: Some(e.to_string()),
            })
        }
    }
}

fn request_battery_cue(shared: &SharedState) -> IpcResponse {
    if shared.paused_until.lock().unwrap().is_some() {
        return IpcResponse::Error("The base station is restarting".to_owned());
    }
    {
        let st = shared.daemon_state.lock().unwrap();
        if !st.connection.audio_is_live() {
            return IpcResponse::Error(
                "Connect the headset to check battery on the base station".to_owned(),
            );
        }
    }
    let id = shared.next_battery_cue_id.fetch_add(1, Ordering::Relaxed);
    let (reply, result) = mpsc::channel();
    let replaced = shared
        .pending_battery_cue
        .lock()
        .unwrap()
        .replace(PendingBatteryCue {
            id,
            start_before: Instant::now() + AUDIO_START_LIMIT,
            reply,
        });
    if let Some(old) = replaced {
        let _ = old.reply.send(IpcResponse::Error(
            "Superseded by a newer battery check request".to_owned(),
        ));
    }
    shared.wake();
    match result.recv_timeout(AUDIO_REPLY_LIMIT) {
        Ok(resp) => resp,
        Err(_) => {
            let mut slot = shared.pending_battery_cue.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.id == id) {
                *slot = None;
            }
            IpcResponse::Error("Could not show battery on the base station".to_owned())
        }
    }
}

/// Queue a 2-second preview of `cue` on the station. It only needs the USB base station, not the
/// headset, and it does not wait: the monitor loop plays it on its next pass.
fn request_preview_cue(shared: &SharedState, cue: CueEvent) -> IpcResponse {
    if shared.paused_until.lock().unwrap().is_some() {
        return IpcResponse::Error("The base station is restarting".to_owned());
    }
    let state = {
        let st = shared.daemon_state.lock().unwrap();
        if !matches!(
            st.connection,
            ConnectionState::Active | ConnectionState::Bypassed | ConnectionState::HeadsetSleeping
        ) {
            return IpcResponse::Error("Connect the base station to preview on it".to_owned());
        }
        st.clone()
    };
    *shared.pending_preview.lock().unwrap() = Some(cue);
    shared.wake();
    IpcResponse::State(Box::new(state))
}

fn reject_pending_audio(shared: &SharedState, message: &str) {
    if let Some(pending) = shared.pending_audio.lock().unwrap().take() {
        let _ = pending.reply.send(IpcResponse::Error(message.to_owned()));
    }
}

fn invalidate_live_audio(shared: &SharedState, message: &str) {
    {
        let mut st = shared.daemon_state.lock().unwrap();
        st.connection = ConnectionState::Reconnecting;
        st.microphone = None;
        if let Some(profiles) = &mut st.onboard_profiles {
            profiles.confirmed_active_slot = None;
            profiles.active_cue = None;
            profiles.ready_to_write = false;
        }
    }
    *shared.explicit_select_slot.lock().unwrap() = None;
    reject_pending_audio(shared, message);
    reject_pending_profile(shared, message);
    reject_pending_battery_cue(shared, message);
    reject_pending_button(shared, message);
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn update_audio_state(st: &mut DaemonState, audio: &GenericAudioSettings) {
    st.playback_volume = Some(playback_volume_raw_to_percent(audio.playback_level));
    st.playback_muted = Some(!audio.playback_unmuted);
    st.chat_mix_level = Some(audio.chat_mix_level);
    update_microphone_state(st, audio);
}

fn update_microphone_state(st: &mut DaemonState, audio: &GenericAudioSettings) {
    let settings = MicrophoneSettings::from(audio);
    st.microphone = settings.levels_valid().then(|| MicrophoneState {
        session: st
            .microphone
            .map_or_else(new_microphone_session, |mic| mic.session),
        muted: audio.microphone_muted,
        settings,
    });
    st.last_sync_unix_seconds = Some(unix_now());
}

fn new_microphone_session() -> u64 {
    static LAST_SESSION: AtomicU64 = AtomicU64::new(0);
    // Include the daemon's wall clock so an old UI cannot reuse a session after a tray restart.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos() as u64);
    LAST_SESSION.fetch_max(now, Ordering::Relaxed);
    LAST_SESSION.fetch_add(1, Ordering::Relaxed) + 1
}

pub fn spawn_or_focus_ui() {
    // If the UI window is already open, bring it to foreground instead of spawning a second one
    let title = to_wide("HyperX EQ — Cloud Alpha 2 Wireless");
    let existing = unsafe { FindWindowW(null(), title.as_ptr()) };
    if !existing.is_null() {
        unsafe {
            ShowWindow(existing, SW_RESTORE);
            SetForegroundWindow(existing);
        }
        return;
    }

    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg("--ui").spawn();
    }
}

fn sync_indicators(
    dev: &mut HidDevice,
    indicators: &mut IndicatorController,
    lighting: &StationLightingConfig,
    last_brightness: &mut Option<u8>,
    shared: &Arc<SharedState>,
) -> Result<(), EngineError> {
    let written = indicators.sync_to_device(dev, lighting)?;
    if written {
        let br = indicators.current_frame(lighting).brightness;
        *last_brightness = Some(br);
        if let Ok(mut st) = shared.daemon_state.lock() {
            st.led_brightness = Some(br);
        }
    }
    Ok(())
}

fn monitor_loop(shared: Arc<SharedState>, hwnd_usize: usize) {
    let wake_event = shared.wake_event as HANDLE;
    let backup_dir = Config::backup_dir();
    let mut controller = ProfileSyncController::new();
    let mut indicators = IndicatorController::new();
    let mut device: Option<HidDevice> = None;
    let mut last_battery: Option<BatteryInfo> = None;
    let mut last_prompt: Option<PromptSoundMode> = None;
    let mut last_brightness: Option<u8> = None;
    let mut last_synced_config: Option<Config> = None;
    let mut last_device_info: Option<crate::protocol::DeviceInfo> = None;
    let mut station_buttons_loaded = false;
    let mut failures: u32 = 0;
    let mut station_timeouts: u32 = 0;

    while !shared.stop_flag.load(Ordering::Acquire) {
        let mut cfg = match Config::load_or_create() {
            Ok(c) => c,
            Err(e) => {
                log_error!("Config load error: {e}");
                Config::default()
            }
        };

        // Transfer any deferred per-slot writes queued while sleeping or via UpdateConfig.
        if let Ok(mut guard) = shared.deferred_slot_writes.lock() {
            for pending in guard.iter_mut() {
                if let Some(write) = pending.take() {
                    controller.queue_slot_write(write);
                }
            }
        }
        let explicit_select = shared.explicit_select_slot.lock().unwrap().take();

        let force = shared.force_reapply.swap(false, Ordering::AcqRel);
        if force {
            indicators.invalidate_hardware_cache();
        }
        indicators.on_config_updated(&cfg.lighting, Instant::now());

        let paused = {
            let mut until = shared.paused_until.lock().unwrap();
            if until.is_some_and(|t| Instant::now() >= t) {
                *until = None;
                *shared.resumed_at.lock().unwrap() = Some(Instant::now());
            }
            until.is_some()
        };
        if paused {
            invalidate_live_audio(&shared, "The base station is restarting");
            if device.take().is_some() {
                log_info!("Released the base station so it can be restarted");
            }
            controller.reset_connection(false);
            indicators.on_usb_disconnected();
            last_device_info = None;
            last_synced_config = None;
            station_buttons_loaded = false;
            failures = 0;
            station_timeouts = 0;
            let mut st = shared.daemon_state.lock().unwrap();
            st.last_message = "Base station restart in progress".to_owned();
            st.onboard_profiles = Some(controller.state_snapshot(&cfg, false));
            st.station_buttons = None;
            drop(st);
            shared.released.store(true, Ordering::Release);
            unsafe { WaitForSingleObject(wake_event, 1_000) };
            continue;
        }

        let settle_left = {
            let mut resumed = shared.resumed_at.lock().unwrap();
            let left = resumed.map_or(Duration::ZERO, |at| RESUME_SETTLE.saturating_sub(at.elapsed()));
            if left.is_zero() && resumed.take().is_some() {
                failures = 0;
                station_timeouts = 0;
            }
            left
        };
        if !settle_left.is_zero() {
            invalidate_live_audio(&shared, "Waiting for the base station");
            device = None;
            controller.reset_connection(false);
            indicators.on_usb_disconnected();
            last_device_info = None;
            last_synced_config = None;
            station_buttons_loaded = false;
            let mut st = shared.daemon_state.lock().unwrap();
            st.last_message = "Waiting for the base station".to_owned();
            st.onboard_profiles = Some(controller.state_snapshot(&cfg, false));
            st.station_buttons = None;
            drop(st);
            unsafe { WaitForSingleObject(wake_event, settle_left.as_millis() as u32) };
            continue;
        }

        if device.is_none() {
            match HidDevice::open_alpha2() {
                Ok(dev) => {
                    invalidate_live_audio(&shared, "The base station reconnected");
                    log_info!(
                        "Detected HyperX Cloud Alpha 2 Wireless base station: {}",
                        dev.path()
                    );
                    device = Some(dev);
                    controller.reset_connection(false);
                    indicators.on_usb_disconnected();
                    last_device_info = None;
                    last_synced_config = None;
                    station_buttons_loaded = false;
                }
                Err(HidError::NotFound) => {
                    reject_pending_audio(&shared, "Headset base station not detected");
                    reject_pending_profile(&shared, "Headset base station not detected");
                    reject_pending_battery_cue(&shared, "Headset base station not detected");
                    reject_pending_button(&shared, "Headset base station not detected");
                    station_buttons_loaded = false;
                    if let Ok(mut st) = shared.daemon_state.lock() {
                        st.station_buttons = None;
                    }
                    indicators.on_usb_disconnected();
                    let profiles = controller.state_snapshot(&cfg, false);
                    update_all_state(
                        &shared,
                        hwnd_usize,
                        MonitorStatus {
                            color: TrayColor::Gray,
                            headline: "Headset base station not connected".to_string(),
                            tooltip: format!("HyperX EQ — Disconnected ({})", cfg.preset_name),
                        },
                        ConnectionState::Disconnected,
                        &cfg,
                        None,
                        None,
                        None,
                        None,
                        Some(profiles),
                        "Headset base station not detected",
                    );
                    unsafe { WaitForSingleObject(wake_event, 5_000) };
                    continue;
                }
                Err(e) => {
                    log_warn!("HID open failed: {e}");
                    let msg = format!("HID error: {e}");
                    reject_pending_audio(&shared, &msg);
                    reject_pending_profile(&shared, &msg);
                    reject_pending_battery_cue(&shared, &msg);
                    reject_pending_button(&shared, &msg);
                    station_buttons_loaded = false;
                    if let Ok(mut st) = shared.daemon_state.lock() {
                        st.station_buttons = None;
                    }
                    indicators.on_usb_disconnected();
                    let profiles = controller.state_snapshot(&cfg, false);
                    update_all_state(
                        &shared,
                        hwnd_usize,
                        MonitorStatus {
                            color: TrayColor::Red,
                            headline: msg.clone(),
                            tooltip: "HyperX EQ — HID open error (retrying)".to_string(),
                        },
                        ConnectionState::Error,
                        &cfg,
                        None,
                        None,
                        None,
                        None,
                        Some(profiles),
                        &msg,
                    );
                    unsafe { WaitForSingleObject(wake_event, 3_000) };
                    continue;
                }
            }
        }

        let dev = device.as_mut().unwrap();

        let mut station_responded = false;
        let result = (|| -> Result<Option<crate::profiles::ProfileSyncOutcome>, EngineError> {
            // Confirm the control endpoint responds before sending any writes, especially on reopen.
            let info = query_device_info(dev)?;
            station_responded = true;
            station_timeouts = 0;
            last_device_info = Some(info.clone());
            {
                let mut st = shared.daemon_state.lock().unwrap();
                st.station_reads = st.station_reads.wrapping_add(1);
                if st.serial.as_deref() != Some(info.serial.as_str()) {
                    last_battery = None;
                    last_prompt = None;
                    last_brightness = None;
                    last_synced_config = None;
                    controller.reset_connection(true);
                    indicators.on_usb_disconnected();
                    st.battery = None;
                    st.battery_minutes_left = None;
                    *shared.battery_watch.lock().unwrap() = BatteryWatch::default();
                    st.playback_volume = None;
                    st.playback_muted = None;
                    st.chat_mix_level = None;
                    st.microphone = None;
                    st.prompt_mode = None;
                    st.led_brightness = None;
                    st.last_sync_unix_seconds = None;
                    st.station_buttons = None;
                    st.connection = ConnectionState::Reconnecting;
                    station_buttons_loaded = false;
                }
                st.serial = Some(info.serial.clone());
                st.mcu_fw = Some(info.mcu_fw);
                st.headset_fw = Some(info.headset_fw);
            }

            // Read onboard station button assignments once per USB connection (read-only; never auto-writes).
            if !station_buttons_loaded {
                match read_station_buttons_state(dev, &info, &backup_dir) {
                    Ok(btn_state) => {
                        indicators.set_station_buttons(Some(&btn_state));
                        if let Ok(mut st) = shared.daemon_state.lock() {
                            st.station_buttons = Some(btn_state);
                        }
                        station_buttons_loaded = true;
                    }
                    Err(ButtonProtocolError::Disconnected) => {
                        invalidate_live_audio(&shared, "The base station disconnected");
                        return Err(EngineError::Hid(HidError::Disconnected));
                    }
                    Err(e) => {
                        log_warn!("Initial station button read failed: {e}");
                        station_buttons_loaded = true;
                    }
                }
            }

            // Play a preview the app asked for. Only the base station is needed for this.
            let preview = shared.pending_preview.lock().unwrap().take();
            if let Some(cue) = preview {
                indicators.preview_cue(cue, Instant::now());
                if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                    dev,
                    &mut indicators,
                    &cfg.lighting,
                    &mut last_brightness,
                    &shared,
                ) {
                    invalidate_live_audio(&shared, "The base station disconnected");
                    return Err(EngineError::Hid(HidError::Disconnected));
                }
            }

            let mut handled_audio = false;
            let pending = shared.pending_audio.lock().unwrap().take();
            if let Some(pending) = pending {
                let response = if Instant::now() >= pending.start_before
                    || shared.resumed_at.lock().unwrap().is_some()
                    || shared.paused_until.lock().unwrap().is_some()
                {
                    IpcResponse::Error("The headset was not available for the audio change".to_owned())
                } else if let Err(message) =
                    audio_request_is_current(&shared, pending.change, pending.microphone_session)
                {
                    IpcResponse::Error(message.to_owned())
                } else {
                    match set_audio(dev, pending.change) {
                        Ok(audio) => {
                            handled_audio = true;
                            let now = Instant::now();
                            let prev_mix = shared.daemon_state.lock().unwrap().chat_mix_level;
                            let prev_vol = shared.daemon_state.lock().unwrap().playback_volume;
                            let new_vol = playback_volume_raw_to_percent(audio.playback_level);
                            let mut st = shared.daemon_state.lock().unwrap();
                            update_audio_state(&mut st, &audio);
                            let snapshot = st.clone();
                            drop(st);

                            indicators.on_live_audio_confirmed(&audio, &cfg.lighting, now);
                            match pending.change {
                                AudioChange::PlaybackVolume { .. } if prev_vol != Some(new_vol) => {
                                    indicators.on_volume_changed(new_vol, &cfg.lighting, now);
                                }
                                AudioChange::ChatMix { .. }
                                    if prev_mix != Some(audio.chat_mix_level) =>
                                {
                                    indicators.on_chat_mix_changed(
                                        audio.chat_mix_level,
                                        &cfg.lighting,
                                        now,
                                    );
                                }
                                _ => {}
                            }
                            if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                                dev,
                                &mut indicators,
                                &cfg.lighting,
                                &mut last_brightness,
                                &shared,
                            ) {
                                invalidate_live_audio(&shared, "The base station disconnected");
                                let _ = pending.reply.send(IpcResponse::State(Box::new(snapshot)));
                                return Err(EngineError::Hid(HidError::Disconnected));
                            }
                            IpcResponse::State(Box::new(snapshot))
                        }
                        Err(EngineError::Hid(HidError::Disconnected)) => {
                            invalidate_live_audio(&shared, "The base station disconnected");
                            let _ = pending
                                .reply
                                .send(IpcResponse::Error("The base station disconnected".to_owned()));
                            return Err(EngineError::Hid(HidError::Disconnected));
                        }
                        Err(e) => {
                            log_warn!("Headset audio change failed: {e}");
                            let needs_refresh =
                                matches!(e, EngineError::Hid(_) | EngineError::HeadsetUnavailable)
                                    || matches!(pending.change, AudioChange::Microphone(_));
                            if needs_refresh {
                                invalidate_live_audio(
                                    &shared,
                                    "The headset audio state needs to refresh",
                                );
                            }
                            let _ = pending.reply.send(IpcResponse::Error(e.to_string()));
                            if needs_refresh {
                                return Err(e);
                            }
                            return Ok(None);
                        }
                    }
                };
                let _ = pending.reply.send(response);
            }

            // Handle explicit profile IPC commands (SelectSlot, WriteSlot, RestoreBackup).
            let pending_profile = shared.pending_profile.lock().unwrap().take();
            if let Some(pending_profile) = pending_profile {
                if Instant::now() >= pending_profile.start_before
                    || shared.resumed_at.lock().unwrap().is_some()
                    || shared.paused_until.lock().unwrap().is_some()
                {
                    let _ = pending_profile.reply.send(IpcResponse::Error(
                        "The headset was not available for the onboard profile change".to_owned(),
                    ));
                } else {
                    let op_result = match pending_profile.op {
                        ProfileOp::SelectSlot { slot } => {
                            controller.select_slot(dev, &mut cfg, &info, &backup_dir, slot)
                        }
                        ProfileOp::WriteSlot {
                            slot,
                            name,
                            gains_db,
                            activate,
                            force: force_slot,
                        } => controller.write_slot(
                            dev,
                            &mut cfg,
                            &info,
                            &backup_dir,
                            PendingSlotWrite {
                                slot,
                                name,
                                gains_db,
                                force: force_slot,
                            },
                            activate,
                        ),
                        ProfileOp::RestoreBackup => {
                            match controller.restore_backup(dev, &mut cfg, &info, &backup_dir) {
                                Ok(restored) => {
                                    if let Err(e) = cfg.save() {
                                        log_error!("Failed to save restored config: {e}");
                                    }
                                    let profiles = controller.state_snapshot(&cfg, true);
                                    let outcome = crate::profiles::ProfileSyncOutcome {
                                        snapshot: crate::engine::HeadsetSnapshot {
                                            info: info.clone(),
                                            rf_connected: true,
                                            audio_settings: Some(restored.audio),
                                            active_slot: restored.restored_slots
                                                [cfg.onboard_slot as usize - 1]
                                                .clone(),
                                            all_slots: restored.restored_slots,
                                            battery: last_battery,
                                            prompt_mode: last_prompt,
                                            led_brightness: last_brightness,
                                        },
                                        profiles,
                                        bands_written: restored.slots_written,
                                        slot_switched: restored.slot_switched,
                                        prompt_updated: false,
                                        config_changed: true,
                                    };
                                    Ok(outcome)
                                }
                                Err(e) => Err(e),
                            }
                        }
                    };

                    match op_result {
                        Ok(outcome) => {
                            if outcome.config_changed
                                && let Err(e) = cfg.save()
                            {
                                log_error!("Failed to save updated profile config: {e}");
                            }
                            apply_sync_outcome_to_state(
                                &shared,
                                hwnd_usize,
                                &cfg,
                                &outcome,
                                &mut last_battery,
                                &mut last_prompt,
                                &mut last_brightness,
                                &mut last_synced_config,
                            );
                            let now = Instant::now();
                            if outcome.snapshot.rf_connected {
                                if let Some(audio) = &outcome.snapshot.audio_settings {
                                    indicators.on_live_audio_confirmed(audio, &cfg.lighting, now);
                                }
                                indicators.on_profile_confirmed(
                                    outcome.profiles.active_cue,
                                    &cfg.lighting,
                                    now,
                                );
                                if let Some(b) = outcome.snapshot.battery {
                                    indicators.on_battery_observed(b, &cfg.lighting, now);
                                }
                            } else {
                                indicators.on_rf_disconnected(&cfg.lighting, now);
                            }
                            let _ = sync_indicators(
                                dev,
                                &mut indicators,
                                &cfg.lighting,
                                &mut last_brightness,
                                &shared,
                            );
                            let st = shared.daemon_state.lock().unwrap().clone();
                            let _ = pending_profile.reply.send(IpcResponse::State(Box::new(st)));
                            return Ok(None);
                        }
                        Err(EngineError::Hid(HidError::Disconnected)) => {
                            invalidate_live_audio(&shared, "The base station disconnected");
                            let _ = pending_profile.reply.send(IpcResponse::Error(
                                "The base station disconnected".to_owned(),
                            ));
                            return Err(EngineError::Hid(HidError::Disconnected));
                        }
                        Err(e) => {
                            log_warn!("Onboard profile operation failed: {e}");
                            let profiles = controller.state_snapshot(&cfg, true);
                            if let Ok(mut st) = shared.daemon_state.lock() {
                                st.onboard_profiles = Some(profiles);
                            }
                            let _ = pending_profile
                                .reply
                                .send(IpcResponse::Error(e.to_string()));
                            return Ok(None);
                        }
                    }
                }
            }

            // Handle explicit station button IPC commands (Write, RestoreKey, RestoreAll, Refresh).
            // These live on the USB base station MCU and work even while the headset is sleeping.
            let pending_button = shared.pending_button.lock().unwrap().take();
            if let Some(pending_button) = pending_button {
                if Instant::now() >= pending_button.start_before
                    || shared.resumed_at.lock().unwrap().is_some()
                    || shared.paused_until.lock().unwrap().is_some()
                {
                    let _ = pending_button.reply.send(IpcResponse::Error(
                        "The base station was not available for the button change".to_owned(),
                    ));
                } else {
                    let op_res = match pending_button.op {
                        ButtonOp::Write { records } => {
                            let table = StationButtonTable::from_raw_records(records);
                            write_station_assignments(
                                dev,
                                Some(info.mcu_fw),
                                &backup_dir,
                                &info.serial,
                                &table,
                            )
                            .map(|(confirmed, backup)| (confirmed, Some(backup)))
                        }
                        ButtonOp::RestoreKey { key, factory } => restore_station_key(
                            dev,
                            Some(info.mcu_fw),
                            &backup_dir,
                            &info.serial,
                            key,
                            factory,
                        )
                        .map(|(confirmed, backup)| (confirmed, Some(backup))),
                        ButtonOp::RestoreAll { factory } => restore_all_station_keys(
                            dev,
                            Some(info.mcu_fw),
                            &backup_dir,
                            &info.serial,
                            factory,
                        )
                        .map(|(confirmed, backup)| (confirmed, Some(backup))),
                        ButtonOp::Refresh => {
                            let backup = load_button_backup(&backup_dir, &info.serial)
                                .ok()
                                .flatten()
                                .map(|b| b.info());
                            read_station_assignments(dev, Some(info.mcu_fw))
                                .map(|table| (table, backup))
                        }
                    };
                    match op_res {
                        Ok((table, backup)) => {
                            let buttons = StationButtonsState {
                                supported: true,
                                records: table.to_raw_records(),
                                backup,
                                error: None,
                            };
                            indicators.set_station_buttons(Some(&buttons));
                            let snapshot = {
                                let mut st = shared.daemon_state.lock().unwrap();
                                st.station_buttons = Some(buttons);
                                st.last_sync_unix_seconds = Some(unix_now());
                                st.clone()
                            };
                            station_buttons_loaded = true;
                            let _ = pending_button
                                .reply
                                .send(IpcResponse::State(Box::new(snapshot)));
                            // A remap or restore can move the Mic mute and Sidetone lights.
                            if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                                dev,
                                &mut indicators,
                                &cfg.lighting,
                                &mut last_brightness,
                                &shared,
                            ) {
                                invalidate_live_audio(&shared, "The base station disconnected");
                                return Err(EngineError::Hid(HidError::Disconnected));
                            }
                            if !force
                                && explicit_select.is_none()
                                && !controller.has_pending_writes()
                                && last_synced_config.as_ref() == Some(&cfg)
                            {
                                return Ok(None);
                            }
                        }
                        Err(ButtonProtocolError::Disconnected) => {
                            invalidate_live_audio(&shared, "The base station disconnected");
                            let _ = pending_button.reply.send(IpcResponse::Error(
                                "The base station disconnected".to_owned(),
                            ));
                            return Err(EngineError::Hid(HidError::Disconnected));
                        }
                        Err(e) => {
                            log_warn!("Station button operation failed: {e}");
                            if let Ok(mut st) = shared.daemon_state.lock()
                                && let Some(btns) = &mut st.station_buttons
                            {
                                btns.error = Some(e.to_string());
                            }
                            let _ = pending_button
                                .reply
                                .send(IpcResponse::Error(e.to_string()));
                            return Ok(None);
                        }
                    }
                }
            }

            // Handle on-demand Battery check cue request from the app or tray.
            let pending_bat = shared.pending_battery_cue.lock().unwrap().take();
            if let Some(pending_bat) = pending_bat {
                let live = shared.daemon_state.lock().unwrap().connection.audio_is_live();
                let resp = if Instant::now() >= pending_bat.start_before
                    || shared.resumed_at.lock().unwrap().is_some()
                    || shared.paused_until.lock().unwrap().is_some()
                    || !live
                {
                    IpcResponse::Error(
                        "Connect the headset to check battery on the base station".to_owned(),
                    )
                } else if let Some(bat) = query_battery(dev).or(last_battery) {
                    last_battery = Some(bat);
                    record_battery(&shared, hwnd_usize, bat, cfg.low_battery_notification);
                    if let Ok(mut st) = shared.daemon_state.lock() {
                        st.battery = Some(BatteryInfoDto::from(bat));
                        st.last_sync_unix_seconds = Some(unix_now());
                    }
                    let now = Instant::now();
                    indicators.on_battery_check(bat.percent, &cfg.lighting, now);
                    match sync_indicators(
                        dev,
                        &mut indicators,
                        &cfg.lighting,
                        &mut last_brightness,
                        &shared,
                    ) {
                        Ok(()) => IpcResponse::Ok(format!(
                            "Showing battery ({}%) on base station",
                            bat.percent
                        )),
                        Err(EngineError::Hid(HidError::Disconnected)) => {
                            invalidate_live_audio(&shared, "The base station disconnected");
                            let _ = pending_bat.reply.send(IpcResponse::Error(
                                "The base station disconnected".to_owned(),
                            ));
                            return Err(EngineError::Hid(HidError::Disconnected));
                        }
                        Err(e) => IpcResponse::Error(format!(
                            "Could not show battery on the base station: {e}"
                        )),
                    }
                } else {
                    IpcResponse::Error("Headset battery status is not available yet".to_owned())
                };
                let _ = pending_bat.reply.send(resp);
                if live
                    && !force
                    && explicit_select.is_none()
                    && !controller.has_pending_writes()
                    && last_synced_config.as_ref() == Some(&cfg)
                {
                    return Ok(None);
                }
            }

            // Fast path: live audio edit with unchanged config and lighting needs no full EQ re-sync.
            if handled_audio
                && !force
                && explicit_select.is_none()
                && !controller.has_pending_writes()
                && last_synced_config.as_ref() == Some(&cfg)
                && shared.daemon_state.lock().unwrap().connection.audio_is_live()
            {
                return Ok(None);
            }

            // Lights belong to the station and can be set while the headset sleeps.
            // `sync_indicators` diffs against the last written frame so idle passes write 0 packets.
            match sync_indicators(
                dev,
                &mut indicators,
                &cfg.lighting,
                &mut last_brightness,
                &shared,
            ) {
                Ok(()) => {}
                Err(EngineError::Hid(HidError::Disconnected)) => {
                    log_info!("Base station disconnected during lighting sync");
                    return Err(EngineError::Hid(HidError::Disconnected));
                }
                Err(e) => {
                    log_warn!("Station lighting sync warning: {e}");
                }
            }
            controller
                .sync(dev, &mut cfg, &info, &backup_dir, force, explicit_select)
                .map(Some)
        })();

        let wait_ms = match result {
            Ok(None) => {
                failures = 0;
                60_000
            }
            Ok(Some(outcome)) => {
                if failures > 0 {
                    log_info!("Base station answered again after {failures} failed attempts");
                }
                failures = 0;
                if outcome.config_changed
                    && let Err(e) = cfg.save()
                {
                    log_error!("Failed to save synced profile config: {e}");
                }
                let next_wait = apply_sync_outcome_to_state(
                    &shared,
                    hwnd_usize,
                    &cfg,
                    &outcome,
                    &mut last_battery,
                    &mut last_prompt,
                    &mut last_brightness,
                    &mut last_synced_config,
                );
                let now = Instant::now();
                if outcome.snapshot.rf_connected {
                    if let Some(audio) = &outcome.snapshot.audio_settings {
                        indicators.on_live_audio_confirmed(audio, &cfg.lighting, now);
                    }
                    indicators.on_profile_confirmed(
                        outcome.profiles.active_cue,
                        &cfg.lighting,
                        now,
                    );
                    if let Some(b) = outcome.snapshot.battery {
                        indicators.on_battery_observed(b, &cfg.lighting, now);
                    }
                } else {
                    indicators.on_rf_disconnected(&cfg.lighting, now);
                }
                if let Some(dev) = device.as_mut()
                    && let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                        dev,
                        &mut indicators,
                        &cfg.lighting,
                        &mut last_brightness,
                        &shared,
                    )
                {
                    log_info!("Base station disconnected during indicator update");
                    invalidate_live_audio(&shared, "The base station disconnected");
                    device = None;
                    controller.reset_connection(false);
                    indicators.on_usb_disconnected();
                    last_device_info = None;
                    last_battery = None;
                    last_synced_config = None;
                    station_buttons_loaded = false;
                    continue;
                }
                next_wait
            }
            Err(EngineError::Hid(HidError::Disconnected)) => {
                log_info!("Base station disconnected");
                invalidate_live_audio(&shared, "The base station disconnected");
                device = None;
                controller.reset_connection(false);
                indicators.on_usb_disconnected();
                last_device_info = None;
                last_battery = None;
                last_synced_config = None;
                station_buttons_loaded = false;
                if let Ok(mut st) = shared.daemon_state.lock() {
                    st.station_buttons = None;
                }
                continue;
            }
            Err(e) => {
                reject_pending_audio(&shared, &e.to_string());
                reject_pending_profile(&shared, &e.to_string());
                reject_pending_battery_cue(&shared, &e.to_string());
                reject_pending_button(&shared, &e.to_string());
                failures += 1;
                let delay = retry_delay(failures);
                // A query that gets no answer is not a lost device: reopening the handle and
                // resending the lights does not help, and hammering the station keeps it stuck.
                if matches!(e, EngineError::Hid(HidError::Io { .. })) {
                    device = None;
                    controller.reset_connection(false);
                    indicators.on_usb_disconnected();
                    last_device_info = None;
                    last_synced_config = None;
                    station_buttons_loaded = false;
                }
                if failures <= 5 || failures.is_multiple_of(10) {
                    log_warn!(
                        "Headset sync failed ({e}); attempt {failures}, next try in {}s",
                        delay.as_secs()
                    );
                }
                if !station_responded
                    && matches!(&e, EngineError::Hid(hid_err) if hid_err.is_unanswered())
                {
                    station_timeouts += 1;
                }
                let stuck = station_timeouts >= NOT_RESPONDING_AFTER;
                let (conn, msg, tooltip) = if stuck {
                    (
                        ConnectionState::NotResponding,
                        if matches!(e, EngineError::Hid(HidError::NoMatchingReply { .. })) {
                            "Base station sent no matching reply • Restart or replug it".to_string()
                        } else {
                            "Base station not responding • Open HyperX EQ to restart it".to_string()
                        },
                        "HyperX EQ — Base station not responding".to_string(),
                    )
                } else {
                    (
                        ConnectionState::Error,
                        format!("Retrying: {e}"),
                        "HyperX EQ — Retrying headset sync".to_string(),
                    )
                };
                let profiles = controller.state_snapshot(&cfg, false);
                update_all_state(
                    &shared,
                    hwnd_usize,
                    MonitorStatus {
                        color: TrayColor::Amber,
                        headline: msg.clone(),
                        tooltip,
                    },
                    conn,
                    &cfg,
                    None,
                    None,
                    None,
                    last_brightness,
                    Some(profiles),
                    &msg,
                );
                unsafe { WaitForSingleObject(wake_event, delay.as_millis() as u32) };
                continue;
            }
        };

        // An EQ on/off change waits out its settle window; sync again when it ends.
        let hold_deadline = controller.write_hold_deadline();
        if hold_deadline.is_some()
            && let Ok(mut st) = shared.daemon_state.lock()
        {
            st.syncing = true;
        }

        // Zero-CPU wait on HID input pipe + wake signal + cue expiration deadline
        loop {
            if shared.stop_flag.load(Ordering::Acquire) {
                break;
            }
            if hold_deadline.is_some_and(|until| Instant::now() >= until) {
                break;
            }
            let Some(dev) = device.as_mut() else {
                break;
            };
            let deadline = indicators.next_deadline().into_iter().chain(hold_deadline).min();
            // Round up, so the wait never ends just before the deadline.
            let timeout_ms = deadline.map_or(wait_ms, |until| {
                let left = until.saturating_duration_since(Instant::now());
                (left.as_micros().div_ceil(1000) as u32).min(wait_ms)
            });
            match dev.wait_notification_or_signal(wake_event, timeout_ms) {
                Ok(WaitEvent::Notification(Notification::BatteryChanged(b))) => {
                    let minutes_left =
                        record_battery(&shared, hwnd_usize, b, cfg.low_battery_notification);
                    if last_battery != Some(b) {
                        last_battery = Some(b);
                        log_info!("Battery update: {}% (charging={})", b.percent, b.charging);
                        if let Ok(mut st) = shared.daemon_state.lock() {
                            st.battery = Some(BatteryInfoDto::from(b));
                            st.last_sync_unix_seconds = Some(unix_now());
                        }
                        let bat_str = battery_suffix(Some(b), minutes_left);
                        let slot_label = cfg.slot_name(cfg.onboard_slot);
                        if let Ok(mut guard) = shared.status.lock() {
                            guard.headline = if cfg.enabled {
                                format!(
                                    "Cloud Alpha 2 • Slot {} ({}){}",
                                    cfg.onboard_slot, slot_label, bat_str
                                )
                            } else {
                                format!("Cloud Alpha 2 • EQ Disabled (Flat){}", bat_str)
                            };
                            guard.tooltip = if cfg.enabled {
                                format!(
                                    "HyperX EQ — Slot {}: {}{}",
                                    cfg.onboard_slot, slot_label, bat_str
                                )
                            } else {
                                format!("HyperX EQ — Bypassed (Flat){}", bat_str)
                            };
                        }
                        unsafe { PostMessageW(hwnd_usize as HWND, WM_STATUS_UPDATE, 0, 0) };
                    }
                    if indicators.on_battery_observed(b, &cfg.lighting, Instant::now()) {
                        match sync_indicators(
                            dev,
                            &mut indicators,
                            &cfg.lighting,
                            &mut last_brightness,
                            &shared,
                        ) {
                            Ok(()) => {}
                            Err(EngineError::Hid(HidError::Disconnected)) => {
                                invalidate_live_audio(&shared, "The base station disconnected");
                                device = None;
                                controller.reset_connection(false);
                                indicators.on_usb_disconnected();
                                last_device_info = None;
                                last_battery = None;
                                last_synced_config = None;
                                break;
                            }
                            Err(e) => {
                                log_warn!("Showing battery indicator failed: {e}");
                            }
                        }
                    }
                    continue;
                }
                Ok(WaitEvent::Notification(Notification::PlaybackLevelChanged { level })) => {
                    if let Ok(mut st) = shared.daemon_state.lock() {
                        st.playback_volume = Some(level);
                        st.last_sync_unix_seconds = Some(unix_now());
                    }
                    if indicators.on_volume_changed(level, &cfg.lighting, Instant::now()) {
                        match sync_indicators(
                            dev,
                            &mut indicators,
                            &cfg.lighting,
                            &mut last_brightness,
                            &shared,
                        ) {
                            Ok(()) => {}
                            Err(EngineError::Hid(HidError::Disconnected)) => {
                                log_info!("Base station disconnected while showing the volume");
                                invalidate_live_audio(&shared, "The base station disconnected");
                                device = None;
                                controller.reset_connection(false);
                                indicators.on_usb_disconnected();
                                last_device_info = None;
                                last_battery = None;
                                last_synced_config = None;
                                break;
                            }
                            Err(e) => {
                                log_warn!("Showing the volume on the station failed: {e}");
                            }
                        }
                    }
                    continue;
                }
                Ok(WaitEvent::Notification(Notification::PlaybackMuteChanged { unmuted })) => {
                    let muted = !unmuted;
                    if let Ok(mut st) = shared.daemon_state.lock() {
                        st.playback_muted = Some(muted);
                        st.last_sync_unix_seconds = Some(unix_now());
                    }
                    continue;
                }
                Ok(WaitEvent::Notification(Notification::ChatMixChanged { level })) => {
                    if (CHAT_MIX_MIN..=CHAT_MIX_MAX).contains(&level) {
                        if let Ok(mut st) = shared.daemon_state.lock() {
                            st.chat_mix_level = Some(level);
                            st.last_sync_unix_seconds = Some(unix_now());
                        }
                        if indicators.on_chat_mix_changed(level, &cfg.lighting, Instant::now()) {
                            match sync_indicators(
                                dev,
                                &mut indicators,
                                &cfg.lighting,
                                &mut last_brightness,
                                &shared,
                            ) {
                                Ok(()) => {}
                                Err(EngineError::Hid(HidError::Disconnected)) => {
                                    invalidate_live_audio(&shared, "The base station disconnected");
                                    device = None;
                                    controller.reset_connection(false);
                                    indicators.on_usb_disconnected();
                                    last_device_info = None;
                                    last_battery = None;
                                    last_synced_config = None;
                                    break;
                                }
                                Err(e) => {
                                    log_warn!("Showing Game/Chat mix indicator failed: {e}");
                                }
                            }
                        }
                        continue;
                    }
                    // Ambiguous value: break to refresh full generic audio state from the headset.
                    break;
                }
                Ok(WaitEvent::Notification(Notification::MicrophoneChanged)) => {
                    if !shared
                        .daemon_state
                        .lock()
                        .unwrap()
                        .connection
                        .audio_is_live()
                    {
                        break;
                    }
                    // This read consumes queued microphone hints through the matching reply.
                    // The notice payload itself has no verified polarity or level mapping.
                    match read_live_audio(dev) {
                        Ok(audio) => {
                            dev.discard_microphone_notifications();
                            update_microphone_state(
                                &mut shared.daemon_state.lock().unwrap(),
                                &audio,
                            );
                            indicators.on_live_audio_confirmed(
                                &audio,
                                &cfg.lighting,
                                Instant::now(),
                            );
                            match sync_indicators(
                                dev,
                                &mut indicators,
                                &cfg.lighting,
                                &mut last_brightness,
                                &shared,
                            ) {
                                Ok(()) => {}
                                Err(EngineError::Hid(HidError::Disconnected)) => {
                                    invalidate_live_audio(&shared, "The base station disconnected");
                                    device = None;
                                    controller.reset_connection(false);
                                    indicators.on_usb_disconnected();
                                    last_device_info = None;
                                    last_battery = None;
                                    last_synced_config = None;
                                    break;
                                }
                                Err(e) => {
                                    log_warn!("Updating microphone indicator failed: {e}");
                                }
                            }
                        }
                        Err(e) => {
                            log_warn!("Microphone status refresh failed: {e}");
                            invalidate_live_audio(
                                &shared,
                                "The headset audio state needs to refresh",
                            );
                            break;
                        }
                    }
                    continue;
                }
                Ok(WaitEvent::Notification(Notification::BrightnessChanged { percent })) => {
                    last_brightness = Some(percent);
                    if let Ok(mut st) = shared.daemon_state.lock() {
                        st.led_brightness = Some(percent);
                    }
                    continue;
                }
                Ok(WaitEvent::Notification(Notification::RfConnectionChanged { connected })) => {
                    log_info!("Headset wireless RF state changed: connected={connected}");
                    if connected {
                        unsafe { WaitForSingleObject(wake_event, 400) };
                    } else {
                        invalidate_live_audio(&shared, "The headset lost its wireless connection");
                        indicators.on_rf_disconnected(&cfg.lighting, Instant::now());
                        if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                            dev,
                            &mut indicators,
                            &cfg.lighting,
                            &mut last_brightness,
                            &shared,
                        ) {
                            device = None;
                            controller.reset_connection(false);
                            indicators.on_usb_disconnected();
                            last_device_info = None;
                            last_battery = None;
                            last_synced_config = None;
                        }
                    }
                    break;
                }
                Ok(WaitEvent::Notification(Notification::PlaybackEqChanged { eq_index })) => {
                    let Some(info) = last_device_info.clone() else {
                        break;
                    };
                    // Refresh cfg from shared state in case lock preference changed.
                    if let Ok(st) = shared.daemon_state.lock() {
                        cfg.lock_active_profile = st.config.lock_active_profile;
                    }
                    match controller.handle_physical_slot_change(dev, &mut cfg, &info, &backup_dir)
                    {
                        Ok(outcome) => {
                            if outcome.config_changed
                                && let Err(e) = cfg.save()
                            {
                                log_error!("Failed to save followed profile config: {e}");
                            }
                            if cfg.lock_active_profile && outcome.slot_switched {
                                log_info!(
                                    "Physical wheel reported slot {eq_index}; restored locked slot {}",
                                    cfg.onboard_slot
                                );
                            } else if outcome.config_changed {
                                log_info!(
                                    "Followed physical station switch to slot {} ({})",
                                    cfg.onboard_slot,
                                    cfg.slot_name(cfg.onboard_slot)
                                );
                            }
                            apply_sync_outcome_to_state(
                                &shared,
                                hwnd_usize,
                                &cfg,
                                &outcome,
                                &mut last_battery,
                                &mut last_prompt,
                                &mut last_brightness,
                                &mut last_synced_config,
                            );
                            let now = Instant::now();
                            if let Some(audio) = &outcome.snapshot.audio_settings {
                                indicators.on_live_audio_confirmed(audio, &cfg.lighting, now);
                            }
                            indicators.on_profile_confirmed(
                                outcome.profiles.active_cue,
                                &cfg.lighting,
                                now,
                            );
                            match sync_indicators(
                                dev,
                                &mut indicators,
                                &cfg.lighting,
                                &mut last_brightness,
                                &shared,
                            ) {
                                Ok(()) => {}
                                Err(EngineError::Hid(HidError::Disconnected)) => {
                                    invalidate_live_audio(&shared, "The base station disconnected");
                                    device = None;
                                    controller.reset_connection(false);
                                    indicators.on_usb_disconnected();
                                    last_device_info = None;
                                    last_battery = None;
                                    last_synced_config = None;
                                    break;
                                }
                                Err(e) => {
                                    log_warn!("Showing profile switch indicator failed: {e}");
                                }
                            }
                            continue;
                        }
                        Err(e) => {
                            log_warn!("Physical slot change confirmation failed: {e}");
                            break;
                        }
                    }
                }
                Ok(WaitEvent::Notification(Notification::Other { .. })) => continue,
                Ok(WaitEvent::WokenBySignal) => {
                    unsafe { ResetEvent(wake_event) };
                    break;
                }
                Ok(WaitEvent::Timeout) => {
                    if indicators.poll_expired(Instant::now()) {
                        match sync_indicators(
                            dev,
                            &mut indicators,
                            &cfg.lighting,
                            &mut last_brightness,
                            &shared,
                        ) {
                            Ok(()) => continue,
                            Err(EngineError::Hid(HidError::Disconnected)) => {
                                invalidate_live_audio(&shared, "The base station disconnected");
                                device = None;
                                controller.reset_connection(false);
                                indicators.on_usb_disconnected();
                                last_device_info = None;
                                last_battery = None;
                                last_synced_config = None;
                                break;
                            }
                            Err(e) => {
                                log_warn!("Restoring station lighting after cue failed: {e}");
                            }
                        }
                    } else if indicators.next_deadline().is_some() {
                        continue;
                    }
                    break;
                }
                Err(HidError::Disconnected) => {
                    log_info!("HID read reported disconnect");
                    invalidate_live_audio(&shared, "The base station disconnected");
                    device = None;
                    controller.reset_connection(false);
                    indicators.on_usb_disconnected();
                    last_device_info = None;
                    last_battery = None;
                    last_synced_config = None;
                    break;
                }
                Err(e) => {
                    log_warn!("HID notification wait error: {e}");
                    invalidate_live_audio(&shared, "The base station connection needs to refresh");
                    device = None;
                    controller.reset_connection(false);
                    indicators.on_usb_disconnected();
                    last_device_info = None;
                    last_synced_config = None;
                    break;
                }
            }
        }
    }
    // Quitting must not drop an EQ change that is still waiting to be written.
    if let (Some(dev), Some(info)) = (device.as_mut(), last_device_info.as_ref()) {
        if let Ok(mut guard) = shared.deferred_slot_writes.lock() {
            for pending in guard.iter_mut() {
                if let Some(write) = pending.take() {
                    controller.queue_slot_write(write);
                }
            }
        }
        match Config::load_or_create() {
            Ok(mut cfg) => match controller.flush_pending(dev, &mut cfg, info, &backup_dir) {
                Ok(Some(outcome)) => {
                    if outcome.config_changed
                        && let Err(e) = cfg.save()
                    {
                        log_error!("Failed to save config before quitting: {e}");
                    }
                }
                Ok(None) => {}
                Err(e) => log_warn!("Could not write the waiting EQ change before quitting: {e}"),
            },
            Err(e) => log_error!("Config load error: {e}"),
        }
    }
    reject_pending_audio(&shared, "The background service is stopping");
    reject_pending_profile(&shared, "The background service is stopping");
    reject_pending_battery_cue(&shared, "The background service is stopping");
    reject_pending_button(&shared, "The background service is stopping");
}

#[allow(clippy::too_many_arguments)]
fn apply_sync_outcome_to_state(
    shared: &Arc<SharedState>,
    hwnd_usize: usize,
    cfg: &Config,
    outcome: &crate::profiles::ProfileSyncOutcome,
    last_battery: &mut Option<BatteryInfo>,
    last_prompt: &mut Option<PromptSoundMode>,
    last_brightness: &mut Option<u8>,
    last_synced_config: &mut Option<Config>,
) -> u32 {
    if let Some(br) = outcome.snapshot.led_brightness {
        *last_brightness = Some(br);
    }
    if !outcome.snapshot.rf_connected {
        *last_synced_config = None;
        update_all_state(
            shared,
            hwnd_usize,
            MonitorStatus {
                color: TrayColor::Amber,
                headline: "Base station ready • Headset sleeping".to_string(),
                tooltip: format!("HyperX EQ — Waiting for headset ({})", cfg.preset_name),
            },
            ConnectionState::HeadsetSleeping,
            cfg,
            None,
            None,
            None,
            *last_brightness,
            Some(outcome.profiles.clone()),
            "Headset sleeping",
        );
        return 10_000;
    }

    *last_synced_config = Some(cfg.clone());
    if let Some(b) = outcome.snapshot.battery {
        *last_battery = Some(b);
        // Before `update_all_state` marks the link live, so a reconnect read is not a drop.
        record_battery(shared, hwnd_usize, b, cfg.low_battery_notification);
    }
    if let Some(pm) = outcome.snapshot.prompt_mode {
        *last_prompt = Some(pm);
    }
    if outcome.bands_written > 0 || outcome.slot_switched || outcome.prompt_updated {
        // Deliberately omit raw serial numbers from logs.
        log_info!(
            "Synced `{}` (enabled={}) to slot {} (bands_written={}, slot_switched={}, prompt_updated={})",
            cfg.slot_name(cfg.onboard_slot),
            cfg.enabled,
            cfg.onboard_slot,
            outcome.bands_written,
            outcome.slot_switched,
            outcome.prompt_updated
        );
    }
    let minutes_left = shared.daemon_state.lock().unwrap().battery_minutes_left;
    let bat_str = battery_suffix(*last_battery, minutes_left);
    let slot_label = cfg.slot_name(cfg.onboard_slot);
    let (color, conn, headline, tooltip) = if cfg.enabled {
        (
            TrayColor::Green,
            ConnectionState::Active,
            format!(
                "Cloud Alpha 2 • Slot {} ({}){}",
                cfg.onboard_slot, slot_label, bat_str
            ),
            format!(
                "HyperX EQ — Slot {}: {}{}",
                cfg.onboard_slot, slot_label, bat_str
            ),
        )
    } else {
        (
            TrayColor::Amber,
            ConnectionState::Bypassed,
            format!("Cloud Alpha 2 • EQ Disabled (Flat){}", bat_str),
            format!("HyperX EQ — Bypassed (Flat){}", bat_str),
        )
    };
    update_all_state(
        shared,
        hwnd_usize,
        MonitorStatus {
            color,
            headline,
            tooltip,
        },
        conn,
        cfg,
        *last_battery,
        outcome.snapshot.audio_settings.as_ref(),
        *last_prompt,
        *last_brightness,
        Some(outcome.profiles.clone()),
        if cfg.enabled {
            "HW DSP Synced"
        } else {
            "EQ Bypassed"
        },
    );
    60_000
}

/// Wait before the next attempt after `failures` failed ones in a row.
fn retry_delay(failures: u32) -> Duration {
    const STEPS: [u64; 5] = [2, 5, 15, 30, 60];
    let i = (failures.max(1) as usize - 1).min(STEPS.len() - 1);
    Duration::from_secs(STEPS[i])
}

/// Feed one battery reading to the low-battery notification and the time-left estimate, which
/// lands in `DaemonState`. Returns true when the notification should show. A reading counts as a
/// drop only when the headset link was already up; the first one after it comes back does not.
fn observe_battery(shared: &SharedState, battery: BatteryInfo, notify: bool) -> bool {
    let mut st = shared.daemon_state.lock().unwrap();
    let reading = if st.connection.audio_is_live() {
        Reading::Live
    } else {
        Reading::Reconnect
    };
    let mut watch = shared.battery_watch.lock().unwrap();
    let show = watch.observe(battery, reading, notify, Instant::now());
    st.battery_minutes_left = watch.minutes_left();
    show
}

/// [`observe_battery`], then ask the tray window to show the notification when it is due.
/// Returns the minutes left, if known.
fn record_battery(
    shared: &SharedState,
    hwnd_usize: usize,
    battery: BatteryInfo,
    notify: bool,
) -> Option<u32> {
    if observe_battery(shared, battery, notify) && hwnd_usize != 0 {
        log_info!("Battery low ({}%); showing a Windows notification", battery.percent);
        unsafe {
            PostMessageW(hwnd_usize as HWND, WM_BATTERY_LOW, battery.percent as WPARAM, 0)
        };
    }
    shared.daemon_state.lock().unwrap().battery_minutes_left
}

/// Battery part of the tray status and tooltip: " • 64%", " • 64% (charging)" or
/// " • 64%, about 12 h left".
fn battery_suffix(battery: Option<BatteryInfo>, minutes_left: Option<u32>) -> String {
    match (battery, minutes_left) {
        (Some(b), _) if b.charging => format!(" • {}% (charging)", b.percent),
        (Some(b), Some(m)) => format!(" • {}%, about {} left", b.percent, format_time_left(m)),
        (Some(b), None) => format!(" • {}%", b.percent),
        (None, _) => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn update_all_state(
    shared: &Arc<SharedState>,
    hwnd_usize: usize,
    new_status: MonitorStatus,
    connection: ConnectionState,
    cfg: &Config,
    battery: Option<BatteryInfo>,
    audio: Option<&GenericAudioSettings>,
    prompt_mode: Option<PromptSoundMode>,
    led_brightness: Option<u8>,
    onboard_profiles: Option<OnboardProfilesState>,
    last_message: &str,
) {
    if let Ok(mut guard) = shared.status.lock() {
        *guard = new_status;
    }
    if let Ok(mut st) = shared.daemon_state.lock() {
        st.connection = connection;
        if !connection.audio_is_live() || audio.is_none() {
            st.microphone = None;
        }
        if connection.audio_is_live() {
            if let Some(b) = battery {
                st.battery = Some(BatteryInfoDto::from(b));
            }
            if let Some(audio) = audio {
                update_audio_state(&mut st, audio);
            }
            if prompt_mode.is_some() {
                st.prompt_mode = prompt_mode;
            }
        }
        if led_brightness.is_some() {
            st.led_brightness = led_brightness;
        }
        if onboard_profiles.is_some() {
            st.onboard_profiles = onboard_profiles;
        }
        st.startup_enabled = is_startup_enabled();
        st.config = cfg.clone();
        st.syncing = false;
        st.last_message = last_message.to_string();
    }
    unsafe {
        PostMessageW(hwnd_usize as HWND, WM_STATUS_UPDATE, 0, 0);
    }
}

fn register_hid_device_notifications(hwnd: HWND) -> *mut core::ffi::c_void {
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

unsafe fn add_or_update_tray_icon(ctx: &WindowContext, msg: u32) -> bool {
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

unsafe fn remove_tray_icon(hwnd: HWND) {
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

/// "Show battery on station" needs a live headset with a known charge, and no alert switch.
fn battery_check_available(st: &DaemonState) -> bool {
    st.connection.audio_is_live() && st.battery.is_some()
}

/// One row of the tray menu: its command (0 for separators), Win32 flags and text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuItem {
    id: usize,
    flags: u32,
    text: String,
}

impl MenuItem {
    fn new(id: usize, flags: u32, text: impl Into<String>) -> Self {
        Self {
            id,
            flags,
            text: text.into(),
        }
    }

    fn separator() -> Self {
        Self::new(0, MF_SEPARATOR, "")
    }
}

/// The tray menu (decision D8): version, status, Open, EQ on, the three slots, the microphone,
/// Show battery on station, Start with Windows and Quit. Settings > Troubleshooting has the rest.
fn tray_menu(st: &DaemonState, headline: &str, startup_enabled: bool) -> Vec<MenuItem> {
    let checked = |on: bool| MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED };
    let grayed = |enabled: bool| MF_STRING | if enabled { 0 } else { MF_GRAYED };
    let live = st.connection.audio_is_live();
    let supported_slots = st
        .onboard_profiles
        .as_ref()
        .map_or(ONBOARD_EQ_SLOT_COUNT as u8, |p| p.supported_slots);
    let active_slot = st
        .onboard_profiles
        .as_ref()
        .and_then(|p| p.confirmed_active_slot)
        .unwrap_or(st.config.onboard_slot);
    let (mic_label, mic_action) = tray_microphone_action(st.live_microphone());

    let mut items = vec![
        MenuItem::new(
            IDM_STATUS,
            MF_STRING | MF_GRAYED,
            format!("HyperX EQ {}", env!("CARGO_PKG_VERSION")),
        ),
        MenuItem::new(IDM_STATUS, MF_STRING | MF_GRAYED, headline),
        MenuItem::separator(),
        MenuItem::new(IDM_OPEN_UI, MF_STRING, "Open HyperX EQ"),
        MenuItem::new(IDM_TOGGLE_EQ, checked(st.config.enabled), "EQ on"),
        MenuItem::separator(),
    ];
    for (slot, id) in (1..=3u8).zip([IDM_SLOT_1, IDM_SLOT_2, IDM_SLOT_3]) {
        let mut flags = grayed(live && slot <= supported_slots);
        if active_slot == slot {
            flags |= MF_CHECKED;
        }
        items.push(MenuItem::new(
            id,
            flags,
            format!("Slot {slot}: {}", st.config.slot_name(slot)),
        ));
    }
    items.extend([
        MenuItem::separator(),
        MenuItem::new(IDM_MICROPHONE, grayed(mic_action.is_some()), mic_label),
        MenuItem::new(
            IDM_SHOW_BATTERY,
            grayed(battery_check_available(st)),
            "Show battery on station",
        ),
        MenuItem::separator(),
        MenuItem::new(IDM_STARTUP, checked(startup_enabled), "Start with Windows"),
        MenuItem::separator(),
        MenuItem::new(IDM_QUIT, MF_STRING, "Quit"),
    ]);
    items
}

unsafe fn show_context_menu(ctx: &WindowContext) {
    let headline = match ctx.shared.status.lock() {
        Ok(s) => s.headline.clone(),
        Err(_) => "HyperX EQ".to_string(),
    };
    let startup_enabled = is_startup_enabled();
    let Ok((items, mic_action)) = ctx.shared.daemon_state.lock().map(|st| {
        (
            tray_menu(&st, &headline, startup_enabled),
            tray_microphone_action(st.live_microphone()).1,
        )
    }) else {
        return;
    };

    let hmenu = unsafe { CreatePopupMenu() };
    if hmenu.is_null() {
        return;
    }

    unsafe {
        for item in &items {
            if item.flags & MF_SEPARATOR != 0 {
                AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
            } else {
                AppendMenuW(hmenu, item.flags, item.id, to_wide(&item.text).as_ptr());
            }
        }

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(ctx.hwnd);
        let selected = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            ctx.hwnd,
            null(),
        ) as usize;
        DestroyMenu(hmenu);
        if selected == IDM_MICROPHONE {
            if let Some((change, session)) = mic_action {
                let shared = Arc::clone(&ctx.shared);
                thread::spawn(move || {
                    if let IpcResponse::Error(message) =
                        request_audio_change(&shared, change, Some(session))
                    {
                        log_warn!("Tray microphone action failed: {message}");
                        MessageBoxW(
                            null_mut(),
                            to_wide(&message).as_ptr(),
                            to_wide("HyperX EQ microphone").as_ptr(),
                            MB_OK | MB_ICONWARNING,
                        );
                    }
                });
            }
        } else if matches!(selected, IDM_SLOT_1 | IDM_SLOT_2 | IDM_SLOT_3) {
            let slot = match selected {
                IDM_SLOT_1 => 1,
                IDM_SLOT_2 => 2,
                _ => 3,
            };
            let shared = Arc::clone(&ctx.shared);
            thread::spawn(move || {
                if let IpcResponse::Error(message) =
                    request_profile_op(&shared, ProfileOp::SelectSlot { slot })
                {
                    log_warn!("Tray profile switch failed: {message}");
                    MessageBoxW(
                        null_mut(),
                        to_wide(&message).as_ptr(),
                        to_wide("HyperX EQ profiles").as_ptr(),
                        MB_OK | MB_ICONWARNING,
                    );
                }
            });
        } else if selected == IDM_SHOW_BATTERY {
            let shared = Arc::clone(&ctx.shared);
            thread::spawn(move || {
                if let IpcResponse::Error(message) = request_battery_cue(&shared) {
                    log_warn!("Tray battery check cue failed: {message}");
                    MessageBoxW(
                        null_mut(),
                        to_wide(&message).as_ptr(),
                        to_wide("HyperX EQ station indicators").as_ptr(),
                        MB_OK | MB_ICONWARNING,
                    );
                }
            });
        } else if selected != 0 {
            PostMessageW(ctx.hwnd, WM_COMMAND, selected, 0);
        }
    }
}

pub(super) fn tray_microphone_action(
    mic: Option<MicrophoneState>,
) -> (&'static str, Option<(AudioChange, u64)>) {
    let Some(mic) = mic else {
        return ("Microphone status unavailable", None);
    };
    let label = if mic.muted {
        "Unmute microphone (muted)"
    } else {
        "Mute microphone (live)"
    };
    (
        label,
        Some((
            AudioChange::Microphone(MicrophoneChange::Mute(!mic.muted)),
            mic.session,
        )),
    )
}

fn reload_hotkeys(ctx: &WindowContext) {
    let shortcuts_cfg = ctx
        .shared
        .daemon_state
        .lock()
        .map(|st| st.config.shortcuts.clone())
        .unwrap_or_default();
    let status = match ctx.hotkeys.lock() {
        Ok(mut mgr) => mgr.sync(&shortcuts_cfg),
        Err(_) => return,
    };
    let active = status.active_count();
    let issues = status.issue_count();
    if let Ok(mut st) = ctx.shared.daemon_state.lock() {
        let prev_feedback = st.shortcuts.as_ref().and_then(|s| s.last_feedback.clone());
        let mut next = status;
        next.last_feedback = prev_feedback;
        st.shortcuts = Some(next);
    }
    if shortcuts_cfg.enabled {
        log_info!("Global shortcuts synced: {active} active, {issues} conflict/error(s)");
    } else {
        log_info!("Global shortcuts disabled (0 registered)");
    }
}

fn record_shortcut_feedback(shared: &SharedState, message: String) {
    if let Ok(mut st) = shared.daemon_state.lock() {
        let entry = st
            .shortcuts
            .get_or_insert_with(ShortcutsRuntimeState::default);
        entry.last_feedback = Some(message);
    }
}

/// Hook foreground changes only while per-game slots are on and have rules.
fn sync_auto_slots_hook(ctx: &WindowContext) {
    let Some(inbox) = &ctx.auto_inbox else {
        return;
    };
    let wanted = ctx
        .shared
        .daemon_state
        .lock()
        .is_ok_and(|st| st.config.auto_slots.is_active());
    let mut hook = ctx.auto_hook.borrow_mut();
    if wanted && hook.is_none() {
        *hook = ForegroundHook::install(Arc::clone(inbox));
        if hook.is_some() {
            log_info!("Per-game slots on: watching which app is in front");
        } else {
            log_warn!("Per-game slots: could not watch which app is in front (err={})", unsafe {
                GetLastError()
            });
        }
    } else if !wanted && hook.take().is_some() {
        log_info!("Per-game slots off");
    }
}

/// What the per-game slot rules need to know: the rules, the slot playing now, and whether the
/// headset is connected with EQ on.
fn auto_slot_view(shared: &SharedState) -> SlotView {
    let st = shared.daemon_state.lock().unwrap();
    SlotView {
        settings: st.config.auto_slots.clone(),
        current: st
            .onboard_profiles
            .as_ref()
            .and_then(|p| p.confirmed_active_slot)
            .unwrap_or(st.config.onboard_slot),
        // With EQ off, selecting another slot would turn EQ back on and write the bypassed
        // slot's curve back to flash, so per-game slots wait until EQ is on again.
        live: st.connection.audio_is_live() && st.config.enabled,
    }
}

/// A per-game switch is the same SelectSlot request as a tray click: offline handling, lock mode
/// and the station cue behave alike, and no flash is written.
fn auto_select_slot(shared: &SharedState, slot: u8) -> IpcResponse {
    if shared.stop_flag.load(Ordering::Acquire) {
        return IpcResponse::Error("The background service is stopping".to_owned());
    }
    let resp = request_profile_op(shared, ProfileOp::SelectSlot { slot });
    if let IpcResponse::Error(message) = &resp {
        log_warn!("Per-game slot switch to Slot {slot} failed: {message}");
    }
    resp
}

fn dispatch_shortcut_async(shared: &Arc<SharedState>, action: ShortcutAction) {
    if shared
        .shortcut_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let worker_shared = Arc::clone(shared);
    thread::spawn(move || {
        struct InFlightGuard(Arc<SharedState>);
        impl Drop for InFlightGuard {
            fn drop(&mut self) {
                self.0.shortcut_in_flight.store(false, Ordering::Release);
            }
        }
        let _guard = InFlightGuard(Arc::clone(&worker_shared));
        match execute_shortcut_action(&worker_shared, action) {
            Ok(msg) => {
                log_info!("Global shortcut executed: {msg}");
                record_shortcut_feedback(&worker_shared, msg);
            }
            Err(err) => {
                log_warn!("Global shortcut `{}` skipped: {err}", action.label());
                record_shortcut_feedback(
                    &worker_shared,
                    format!("{}: {err}", action.label()),
                );
            }
        }
    });
}

/// Route a triggered PC global shortcut through the exact same verified daemon handlers
/// as the UI and tray menu. Never runs on startup or reconnect, and never unmutes without
/// an explicit user hotkey trigger and a confirmed live microphone session.
fn execute_shortcut_action(
    shared: &SharedState,
    action: ShortcutAction,
) -> Result<String, String> {
    let (live, chat_mix_level, playback_muted, live_mic) = {
        let st = shared.daemon_state.lock().unwrap();
        (
            st.connection.audio_is_live(),
            st.chat_mix_level,
            st.playback_muted,
            st.live_microphone(),
        )
    };

    let finish = |resp: IpcResponse, ok_msg: String| match resp {
        IpcResponse::Ok(_) | IpcResponse::State(_) => Ok(ok_msg),
        IpcResponse::Error(err) => Err(err),
    };

    match action {
        ShortcutAction::ChatMixTowardGame => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            let Some(current) = chat_mix_level else {
                return Err("Game/Chat mix status is not available yet".to_owned());
            };
            let next = current.saturating_sub(1).clamp(CHAT_MIX_MIN, CHAT_MIX_MAX);
            let label = format_chat_mix_raw(next).unwrap_or_else(|| format!("raw {next}"));
            if next == current {
                return Ok(format!("Game/Chat already at {label}"));
            }
            finish(
                request_audio_change(shared, AudioChange::ChatMix { level: next }, None),
                format!("Game/Chat set to {label}"),
            )
        }
        ShortcutAction::ChatMixTowardChat => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            let Some(current) = chat_mix_level else {
                return Err("Game/Chat mix status is not available yet".to_owned());
            };
            let next = current.saturating_add(1).clamp(CHAT_MIX_MIN, CHAT_MIX_MAX);
            let label = format_chat_mix_raw(next).unwrap_or_else(|| format!("raw {next}"));
            if next == current {
                return Ok(format!("Game/Chat already at {label}"));
            }
            finish(
                request_audio_change(shared, AudioChange::ChatMix { level: next }, None),
                format!("Game/Chat set to {label}"),
            )
        }
        ShortcutAction::ChatMixCenter => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            finish(
                request_audio_change(
                    shared,
                    AudioChange::ChatMix {
                        level: CHAT_MIX_CENTER,
                    },
                    None,
                ),
                "Game/Chat centered (0)".to_owned(),
            )
        }
        ShortcutAction::TogglePlaybackMute => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            let Some(muted) = playback_muted else {
                return Err("Playback mute status is not available yet".to_owned());
            };
            let target = !muted;
            finish(
                request_audio_change(shared, AudioChange::PlaybackMute { muted: target }, None),
                if target {
                    "Playback muted".to_owned()
                } else {
                    "Playback unmuted".to_owned()
                },
            )
        }
        ShortcutAction::MuteMicrophone => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Mute(true)),
                    Some(mic.session),
                ),
                "Microphone muted".to_owned(),
            )
        }
        ShortcutAction::UnmuteMicrophone => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Mute(false)),
                    Some(mic.session),
                ),
                "Microphone unmuted".to_owned(),
            )
        }
        ShortcutAction::ToggleMicrophoneMute => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            let target = !mic.muted;
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Mute(target)),
                    Some(mic.session),
                ),
                if target {
                    "Microphone muted".to_owned()
                } else {
                    "Microphone unmuted".to_owned()
                },
            )
        }
        ShortcutAction::ToggleSidetone => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            let target = !mic.settings.monitoring;
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Monitoring(target)),
                    Some(mic.session),
                ),
                if target {
                    "Sidetone enabled".to_owned()
                } else {
                    "Sidetone disabled".to_owned()
                },
            )
        }
        ShortcutAction::SelectSlot1 | ShortcutAction::SelectSlot2 | ShortcutAction::SelectSlot3 => {
            let slot = match action {
                ShortcutAction::SelectSlot1 => 1,
                ShortcutAction::SelectSlot2 => 2,
                _ => 3,
            };
            finish(
                request_profile_op(shared, ProfileOp::SelectSlot { slot }),
                format!("Selected onboard EQ Slot {slot}"),
            )
        }
        ShortcutAction::ShowBatteryOnStation => finish(
            request_battery_cue(shared),
            "Showed battery charge on base station".to_owned(),
        ),
    }
}

unsafe extern "system" fn wnd_proc(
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

const TRAY_ICON_SIZE: usize = 32;

/// RGBA pixels, top row first, of the 32x32 tray icon for `key`: the HyperX EQ app icon (dark
/// squircle, silver headphones, crimson EQ bars) with a bright status dot and the battery bar.
fn tray_icon_rgba(key: TrayIconKey) -> Vec<u8> {
    const W: usize = TRAY_ICON_SIZE;
    const SS: usize = 3;
    let (r, g, b) = key.color.badge_rgb();
    let badge_col = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let inv = 1.0 / (W * SS) as f32;
    let ss2 = (SS * SS) as f32;
    let mut rgba = vec![0u8; W * W * 4];

    for y in 0..W {
        for x in 0..W {
            let mut ar = 0.0f32;
            let mut ag = 0.0f32;
            let mut ab = 0.0f32;
            let mut aa = 0.0f32;

            for sy in 0..SS {
                let v = ((y * SS + sy) as f32 + 0.5) * inv;
                for sx in 0..SS {
                    let u = ((x * SS + sx) as f32 + 0.5) * inv;
                    let mut c = sample_tray_icon(u, v, Some(badge_col));
                    if let Some(bar) = key.battery {
                        c = sample_battery_bar(c, u, v, bar);
                    }
                    let (sr, sg, sb, sa) = c;
                    ar += sr * sa;
                    ag += sg * sa;
                    ab += sb * sa;
                    aa += sa;
                }
            }

            let out_a = (aa / ss2).clamp(0.0, 1.0);
            let (pr, pg, pb) = if out_a > 1e-5 {
                (
                    ((ar / ss2) / out_a).clamp(0.0, 1.0),
                    ((ag / ss2) / out_a).clamp(0.0, 1.0),
                    ((ab / ss2) / out_a).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0, 0.0)
            };

            let idx = (y * W + x) * 4;
            rgba[idx] = (pr * 255.0).round() as u8;
            rgba[idx + 1] = (pg * 255.0).round() as u8;
            rgba[idx + 2] = (pb * 255.0).round() as u8;
            rgba[idx + 3] = (out_a * 255.0).round() as u8;
        }
    }
    rgba
}

/// Blend the battery bar over `col`: a dark track along the bottom left, clear of the status
/// dot, filled from the left. Red when low, green while charging, silver otherwise. Its edges sit
/// on whole pixels of the 32 px icon so it stays readable when Windows shows it at 16 px.
fn sample_battery_bar(
    col: (f32, f32, f32, f32),
    u: f32,
    v: f32,
    bar: BatteryBar,
) -> (f32, f32, f32, f32) {
    const PX: f32 = 1.0 / TRAY_ICON_SIZE as f32;
    // Track and the well inside it, in icon pixels: (left, top, right, bottom).
    const TRACK: (f32, f32, f32, f32) = (2.0, 25.0, 18.0, 31.0);
    const WELL: (f32, f32, f32, f32) = (3.0, 26.0, 17.0, 30.0);
    // Even 10 % shows as two lit pixels.
    const MIN_FILL: f32 = 2.0;
    let aa = 0.25 * PX;
    let rect = |(l, t, r, b): (f32, f32, f32, f32), radius: f32| {
        let d = sdf_rounded_box(
            u,
            v,
            (l + r) * 0.5 * PX,
            (t + b) * 0.5 * PX,
            (r - l) * 0.5 * PX,
            (b - t) * 0.5 * PX,
            radius * PX,
        );
        1.0 - smoothstep(-aa, aa, d)
    };
    let track_a = rect(TRACK, 1.0);
    if track_a <= 0.0 {
        return col;
    }
    let mut col = blend_rgba(col, (0.07, 0.08, 0.10, track_a));
    let well_a = rect(WELL, 0.0);
    if well_a <= 0.0 {
        return col;
    }
    let width = WELL.2 - WELL.0;
    let fill_px = if bar.tenths == 0 {
        0.0
    } else {
        (width * f32::from(bar.tenths) / 10.0).max(MIN_FILL)
    };
    let filled = 1.0 - smoothstep(-aa, aa, u - (WELL.0 + fill_px) * PX);
    let fill = if bar.low {
        (0.94, 0.27, 0.27)
    } else if bar.charging {
        (0.13, 0.77, 0.37)
    } else {
        (0.93, 0.95, 0.98)
    };
    let empty = (0.25, 0.27, 0.32);
    let mix = |a: f32, b: f32| a + (b - a) * filled;
    col = blend_rgba(
        col,
        (
            mix(empty.0, fill.0),
            mix(empty.1, fill.1),
            mix(empty.2, fill.2),
            well_a,
        ),
    );
    col
}

/// Make the tray icon for `key`, or null when Windows refuses.
fn make_tray_icon(key: TrayIconKey) -> HICON {
    const W: usize = TRAY_ICON_SIZE;
    const H: usize = TRAY_ICON_SIZE;

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: W as i32,
            biHeight: -(H as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [unsafe { std::mem::zeroed() }],
    };

    let mut bits_ptr: *mut core::ffi::c_void = null_mut();
    let hdc = unsafe { GetDC(null_mut()) };
    let color_bmp: HBITMAP = unsafe {
        CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0)
    };
    if !hdc.is_null() {
        unsafe { ReleaseDC(null_mut(), hdc) };
    }

    if color_bmp.is_null() || bits_ptr.is_null() {
        log_warn!("CreateDIBSection failed (err={})", unsafe { GetLastError() });
        return null_mut();
    }

    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, W * H * 4) };
    let mut mask_bits = [0xFFu8; (W / 8) * H];
    // The DIB stores BGRA.
    let rgba = tray_icon_rgba(key);
    for (i, (dst, src)) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rgba.as_chunks::<4>().0)
        .enumerate()
    {
        *dst = [src[2], src[1], src[0], src[3]];
        if src[3] >= 128 {
            let (x, y) = (i % W, i / W);
            mask_bits[y * (W / 8) + (x / 8)] &= !(0x80 >> (x % 8));
        }
    }

    unsafe {
        let mask_bmp: HBITMAP = CreateBitmap(W as i32, H as i32, 1, 1, mask_bits.as_ptr() as *const _);
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info);
        if icon.is_null() {
            log_warn!("CreateIconIndirect failed (err={})", GetLastError());
        }
        DeleteObject(color_bmp as _);
        if !mask_bmp.is_null() {
            DeleteObject(mask_bmp as _);
        }
        icon
    }
}

/// Shared clean app icon sampler used by the egui viewport icon.
pub fn sample_app_icon_rgba(u: f32, v: f32) -> (f32, f32, f32, f32) {
    sample_tray_icon(u, v, None)
}

fn sdf_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let dx = (px - cx).abs() - hx + r;
    let dy = (py - cy).abs() - hy + r;
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
}

fn sdf_capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h) - r
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn blend_rgba(dst: (f32, f32, f32, f32), src: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let out_a = src.3 + dst.3 * (1.0 - src.3);
    if out_a <= 1e-6 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let k = dst.3 * (1.0 - src.3);
    (
        (src.0 * src.3 + dst.0 * k) / out_a,
        (src.1 * src.3 + dst.1 * k) / out_a,
        (src.2 * src.3 + dst.2 * k) / out_a,
        out_a,
    )
}

fn sample_tray_icon(u: f32, v: f32, badge: Option<(f32, f32, f32)>) -> (f32, f32, f32, f32) {
    let aa = 0.022;
    let mut col = (0.0, 0.0, 0.0, 0.0);

    let bg_d = sdf_rounded_box(u, v, 0.5, 0.5, 0.46, 0.46, 0.20);
    let bg_a = 1.0 - smoothstep(-aa, aa, bg_d);
    if bg_a > 0.0 {
        let rim = smoothstep(-0.045, -0.015, bg_d) * (1.0 - smoothstep(-0.008, 0.01, bg_d));
        col = blend_rgba(
            col,
            (
                (0.09 + 0.16 * rim).min(1.0),
                (0.095 + 0.17 * rim).min(1.0),
                (0.13 + 0.22 * rim).min(1.0),
                bg_a,
            ),
        );
    }

    let arch_cy = 0.53;
    let arch_r = 0.30;
    let d_arch = if v <= arch_cy + 0.04 {
        ((u - 0.5).hypot(v - arch_cy) - arch_r).abs() - 0.050
    } else {
        (u - (0.5 - arch_r))
            .hypot(v - arch_cy)
            .min((u - (0.5 + arch_r)).hypot(v - arch_cy))
            - 0.050
    };
    let cup_l = sdf_rounded_box(u, v, 0.215, 0.61, 0.070, 0.145, 0.052);
    let cup_r = sdf_rounded_box(u, v, 0.785, 0.61, 0.070, 0.145, 0.052);
    let hp_a = 1.0 - smoothstep(-aa, aa, d_arch.min(cup_l).min(cup_r));
    if hp_a > 0.0 {
        col = blend_rgba(col, (0.93, 0.95, 0.98, hp_a));
    }

    let bars = [(0.38, 0.28), (0.50, 0.15), (0.62, 0.26)];
    let base_y = 0.74;
    for (bx, bh) in bars {
        let bd = sdf_capsule(u, v, bx, base_y - bh, bx, base_y, 0.036);
        let ba = 1.0 - smoothstep(-aa, aa, bd);
        if ba > 0.0 {
            col = blend_rgba(col, (0.96, 0.18, 0.28, ba));
        }
    }

    if let Some(badge) = badge {
        let dot_d = (u - 0.79).hypot(v - 0.79);
        let ring_a = 1.0 - smoothstep(-aa, aa, dot_d - 0.205);
        if ring_a > 0.0 {
            col = blend_rgba(col, (0.07, 0.08, 0.10, ring_a));
        }
        let dot_a = 1.0 - smoothstep(-aa, aa, dot_d - 0.145);
        if dot_a > 0.0 {
            col = blend_rgba(col, (badge.0, badge.1, badge.2, dot_a));
        }
    }

    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_to_once_a_minute() {
        let secs: Vec<u64> = (1..=7).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(secs, [2, 5, 15, 30, 60, 60, 60]);
    }

    fn make_shared(connection: ConnectionState) -> Arc<SharedState> {
        let wake_event = unsafe { CreateEventW(null(), 0, 0, null()) };
        let cfg = Config::default();
        Arc::new(SharedState {
            status: Mutex::new(MonitorStatus::initial(&cfg)),
            daemon_state: Mutex::new(DaemonState {
                connection,
                serial: Some("TEST0001".to_owned()),
                mcu_fw: Some(24873),
                headset_fw: Some(0x3129),
                battery: None,
                battery_minutes_left: None,
                playback_volume: Some(80),
                playback_muted: Some(false),
                chat_mix_level: Some(128),
                microphone: None,
                prompt_mode: Some(PromptSoundMode::Tone),
                led_brightness: Some(50),
                startup_enabled: false,
                config: cfg,
                syncing: false,
                last_message: String::new(),
                last_sync_unix_seconds: Some(1_700_000_000),
                station_reads: 1,
                onboard_profiles: Some(OnboardProfilesState::unknown()),
                shortcuts: Some(ShortcutsRuntimeState::default()),
                station_buttons: None,
            }),
            stop_flag: Arc::new(AtomicBool::new(false)),
            force_reapply: AtomicBool::new(false),
            next_audio_id: AtomicU64::new(1),
            pending_audio: Mutex::new(None),
            next_profile_id: AtomicU64::new(1),
            pending_profile: Mutex::new(None),
            next_battery_cue_id: AtomicU64::new(1),
            pending_battery_cue: Mutex::new(None),
            pending_preview: Mutex::new(None),
            next_button_id: AtomicU64::new(1),
            pending_button: Mutex::new(None),
            deferred_slot_writes: Mutex::new([None, None, None]),
            explicit_select_slot: Mutex::new(None),
            resumed_at: Mutex::new(None),
            paused_until: Mutex::new(None),
            released: AtomicBool::new(false),
            shortcut_in_flight: AtomicBool::new(false),
            battery_watch: Mutex::new(BatteryWatch::default()),
            wake_event: wake_event as usize,
        })
    }

    #[test]
    fn audio_requests_validate_bounds_reject_offline_and_cancel_on_disconnect() {
        let sleeping = make_shared(ConnectionState::HeadsetSleeping);
        let resp = request_audio_change(&sleeping, AudioChange::ChatMix { level: 125 }, None);
        assert!(matches!(resp, IpcResponse::Error(_)));
        assert!(sleeping.pending_audio.lock().unwrap().is_none());
        unsafe { CloseHandle(sleeping.wake_event as HANDLE) };

        let live = make_shared(ConnectionState::Bypassed);
        // Invalid value fails before queuing.
        let bad = request_audio_change(&live, AudioChange::ChatMix { level: 140 }, None);
        assert!(matches!(bad, IpcResponse::Error(_)));
        assert!(live.pending_audio.lock().unwrap().is_none());

        // Disconnect while a request is pending rejects it and leaves nothing to replay.
        let worker_shared = Arc::clone(&live);
        let handle = thread::spawn(move || {
            request_audio_change(
                &worker_shared,
                AudioChange::PlaybackMute { muted: true },
                None,
            )
        });
        while live.pending_audio.lock().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        reject_pending_audio(&live, "The base station disconnected");
        let resp = handle.join().unwrap();
        assert!(matches!(resp, IpcResponse::Error(ref m) if m.contains("disconnected")));
        assert!(live.pending_audio.lock().unwrap().is_none());
        unsafe { CloseHandle(live.wake_event as HANDLE) };
    }

    #[test]
    fn update_audio_state_tracks_polarity_and_sync_timestamp() {
        let shared = make_shared(ConnectionState::Active);
        let mut st = shared.daemon_state.lock().unwrap();
        st.last_sync_unix_seconds = None;
        let audio = GenericAudioSettings {
            features_l: 0,
            features_h: 0,
            microphone_muted: true,
            microphone_level: 10,
            microphone_polar_pattern: 0,
            global_filter_high_pass: false,
            global_filter_low_pass: false,
            sidetone_enabled: true,
            sidetone_level: 8,
            balance_enabled: false,
            balance_level: 0,
            chat_mix_level: 125,
            playback_unmuted: false,
            playback_level: 15,
            playback_eq_index: 1,
            microphone_eq_index: 0,
            playback_eq_step: 1,
            microphone_eq_step: 1,
            playback_total_onboard_eq: 3,
            microphone_total_onboard_eq: 0,
            playback_total_bands: 10,
            microphone_total_bands: 0,
            reverse_mute_lighting: false,
        };
        update_audio_state(&mut st, &audio);
        assert_eq!(st.playback_volume, Some(75));
        assert_eq!(st.playback_muted, Some(true));
        assert_eq!(st.chat_mix_level, Some(125));
        let mic = st.live_microphone().unwrap();
        assert!(mic.muted);
        assert_eq!(
            mic.settings,
            MicrophoneSettings {
                gain: 10,
                monitoring: true,
                sidetone: 8
            }
        );
        assert_eq!(
            tray_microphone_action(Some(mic)).1,
            Some((
                AudioChange::Microphone(MicrophoneChange::Mute(false)),
                mic.session
            ))
        );

        let mut physical = audio;
        physical.microphone_muted = false;
        physical.microphone_level = 6;
        physical.sidetone_enabled = false;
        physical.sidetone_level = 4;
        update_audio_state(&mut st, &physical);
        let live = st.live_microphone().unwrap();
        assert_eq!(live.session, mic.session);
        assert_eq!(
            live.settings,
            MicrophoneSettings {
                gain: 6,
                monitoring: false,
                sidetone: 4
            }
        );
        assert_eq!(
            tray_microphone_action(Some(live)).1,
            Some((
                AudioChange::Microphone(MicrophoneChange::Mute(true)),
                mic.session
            ))
        );
        assert!(st.last_sync_unix_seconds.is_some());
        drop(st);
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
    }

    #[test]
    fn stale_tray_and_ipc_mute_actions_are_rejected_after_a_link_loss() {
        let shared = make_shared(ConnectionState::Active);
        let unmute = AudioChange::Microphone(MicrophoneChange::Mute(false));
        assert!(matches!(
            request_audio_change(&shared, unmute, None),
            IpcResponse::Error(_)
        ));

        let mic = MicrophoneState {
            muted: true,
            settings: MicrophoneSettings {
                gain: 8,
                monitoring: false,
                sidetone: 8,
            },
            session: new_microphone_session(),
        };
        shared.daemon_state.lock().unwrap().microphone = Some(mic);
        let queued = Arc::clone(&shared);
        let worker =
            thread::spawn(move || request_audio_change(&queued, unmute, Some(mic.session)));
        assert_eq!(
            unsafe { WaitForSingleObject(shared.wake_event as HANDLE, 1000) },
            0
        );
        invalidate_live_audio(&shared, "The headset lost its wireless connection");
        assert!(
            matches!(worker.join().unwrap(), IpcResponse::Error(message) if message.contains("wireless"))
        );
        assert!(shared.pending_audio.lock().unwrap().is_none());
        assert!(
            shared
                .daemon_state
                .lock()
                .unwrap()
                .live_microphone()
                .is_none()
        );

        {
            let mut st = shared.daemon_state.lock().unwrap();
            st.connection = ConnectionState::Active;
            st.microphone = Some(MicrophoneState {
                session: new_microphone_session(),
                ..mic
            });
        }
        let response = handle_ipc_request(
            &shared,
            0,
            IpcRequest::SetAudio {
                change: unmute,
                microphone_session: Some(mic.session),
            },
        );
        assert!(matches!(response, IpcResponse::Error(message) if message.contains("refresh")));
        assert!(shared.pending_audio.lock().unwrap().is_none());
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
    }

    #[test]
    fn profile_select_rejects_offline_invalid_slot_and_cancels_on_disconnect() {
        let sleeping = make_shared(ConnectionState::HeadsetSleeping);
        let resp = request_profile_op(&sleeping, ProfileOp::SelectSlot { slot: 2 });
        assert!(matches!(resp, IpcResponse::Error(_)));
        assert!(sleeping.pending_profile.lock().unwrap().is_none());
        unsafe { CloseHandle(sleeping.wake_event as HANDLE) };

        let live = make_shared(ConnectionState::Active);
        let bad = request_profile_op(&live, ProfileOp::SelectSlot { slot: 4 });
        assert!(matches!(bad, IpcResponse::Error(_)));
        assert!(live.pending_profile.lock().unwrap().is_none());

        let worker_shared = Arc::clone(&live);
        let handle = thread::spawn(move || {
            request_profile_op(&worker_shared, ProfileOp::SelectSlot { slot: 2 })
        });
        while live.pending_profile.lock().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        invalidate_live_audio(&live, "The base station disconnected");
        let resp = handle.join().unwrap();
        assert!(matches!(resp, IpcResponse::Error(ref m) if m.contains("disconnected")));
        assert!(live.pending_profile.lock().unwrap().is_none());
        unsafe { CloseHandle(live.wake_event as HANDLE) };
    }

    #[test]
    fn unrelated_config_save_never_reverses_physical_slot_in_follow_mode() {
        let mut prev = Config::default();
        prev.set_slot_curve(1, "Music", [2.0; 10]);
        prev.set_slot_curve(2, "Gaming", [-1.0; 10]);
        prev.onboard_slot = 1;
        prev.lock_active_profile = false;

        let mut onboard = OnboardProfilesState::unknown();
        onboard.confirmed_active_slot = Some(2);
        onboard.slots[1].hardware_gains_db = Some([-1.0; 10]);

        // User changed lighting only while physical station had moved to slot 2.
        let mut incoming = prev.clone();
        incoming.lighting.brightness = 75;
        let (writes, explicit) =
            reconcile_update_config(&prev, Some(&onboard), &mut incoming, false);
        assert!(writes.is_empty());
        assert_eq!(explicit, None);
        assert_eq!(incoming.onboard_slot, 2);
        assert_eq!(incoming.gains_db, [-1.0; 10]);
        assert_eq!(incoming.lighting.brightness, 75);

        // Editing slot 1 curve produces a targeted write ONLY for slot 1.
        let mut edit_slot1 = prev.clone();
        edit_slot1.set_slot_curve(1, "Music", [3.5; 10]);
        let (writes, _) = reconcile_update_config(&prev, None, &mut edit_slot1, false);
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].slot, 1);
        assert_eq!(writes[0].gains_db, [3.5; 10]);
    }

    #[test]
    fn preview_requests_need_only_the_station_and_keep_just_the_latest_cue() {
        let gone = make_shared(ConnectionState::Disconnected);
        assert!(matches!(
            request_preview_cue(&gone, CueEvent::MicMuted),
            IpcResponse::Error(_)
        ));
        assert!(gone.pending_preview.lock().unwrap().is_none());
        unsafe { CloseHandle(gone.wake_event as HANDLE) };

        // The station lights up even while the headset sleeps, and nothing has to be enabled.
        let sleeping = make_shared(ConnectionState::HeadsetSleeping);
        assert!(matches!(
            request_preview_cue(&sleeping, CueEvent::LowBattery { percent: 12 }),
            IpcResponse::State(_)
        ));
        assert!(matches!(
            request_preview_cue(&sleeping, CueEvent::RfDisconnect),
            IpcResponse::State(_)
        ));
        assert_eq!(
            *sleeping.pending_preview.lock().unwrap(),
            Some(CueEvent::RfDisconnect)
        );
        unsafe { CloseHandle(sleeping.wake_event as HANDLE) };
    }
    #[test]
    fn battery_cue_request_checks_live_and_cancels_on_disconnect() {
        let sleeping = make_shared(ConnectionState::HeadsetSleeping);
        assert!(matches!(
            request_battery_cue(&sleeping),
            IpcResponse::Error(_)
        ));
        assert!(sleeping.pending_battery_cue.lock().unwrap().is_none());
        unsafe { CloseHandle(sleeping.wake_event as HANDLE) };

        // Stealth mode, enqueue, then disconnect -> rejects without replay.
        let live = make_shared(ConnectionState::Active);
        live.daemon_state.lock().unwrap().config.lighting.set_stealth_mode();
        let worker_shared = Arc::clone(&live);
        let handle = thread::spawn(move || request_battery_cue(&worker_shared));
        while live.pending_battery_cue.lock().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        invalidate_live_audio(&live, "The base station disconnected");
        let resp = handle.join().unwrap();
        assert!(matches!(resp, IpcResponse::Error(ref msg) if msg.contains("disconnected")));
        assert!(live.pending_battery_cue.lock().unwrap().is_none());
        unsafe { CloseHandle(live.wake_event as HANDLE) };
    }

    #[test]
    fn global_shortcuts_route_through_verified_daemon_paths_and_reject_offline_or_unconfirmed_mic() {
        // Offline / sleeping headset rejects audio, mic, profile, and battery shortcuts without queuing.
        let sleeping = make_shared(ConnectionState::HeadsetSleeping);
        for action in [
            ShortcutAction::ChatMixTowardGame,
            ShortcutAction::ChatMixTowardChat,
            ShortcutAction::ChatMixCenter,
            ShortcutAction::TogglePlaybackMute,
            ShortcutAction::MuteMicrophone,
            ShortcutAction::UnmuteMicrophone,
            ShortcutAction::ToggleMicrophoneMute,
            ShortcutAction::ToggleSidetone,
            ShortcutAction::SelectSlot2,
            ShortcutAction::ShowBatteryOnStation,
        ] {
            assert!(
                execute_shortcut_action(&sleeping, action).is_err(),
                "{action:?} must fail cleanly while headset sleeps"
            );
        }
        assert!(sleeping.pending_audio.lock().unwrap().is_none());
        assert!(sleeping.pending_profile.lock().unwrap().is_none());
        assert!(sleeping.pending_battery_cue.lock().unwrap().is_none());
        unsafe { CloseHandle(sleeping.wake_event as HANDLE) };

        // Live headset without confirmed microphone state rejects all mic shortcuts (never unmutes!).
        let live = make_shared(ConnectionState::Active);
        for mic_action in [
            ShortcutAction::MuteMicrophone,
            ShortcutAction::UnmuteMicrophone,
            ShortcutAction::ToggleMicrophoneMute,
            ShortcutAction::ToggleSidetone,
        ] {
            assert!(execute_shortcut_action(&live, mic_action).is_err());
        }
        assert!(live.pending_audio.lock().unwrap().is_none());

        // Confirmed live microphone + audio routes each action with the exact verified request and session.
        let mic_session = new_microphone_session();
        {
            let mut st = live.daemon_state.lock().unwrap();
            st.chat_mix_level = Some(128);
            st.playback_muted = Some(false);
            st.microphone = Some(MicrophoneState {
                session: mic_session,
                muted: true,
                settings: MicrophoneSettings {
                    gain: 12,
                    monitoring: false,
                    sidetone: 8,
                },
            });
        }

        // Helper: run execute_shortcut_action on a background thread and intercept the queued AudioChange.
        let expect_audio = |action: ShortcutAction, expected: AudioChange, expected_sess: Option<u64>| {
            let s = Arc::clone(&live);
            let h = thread::spawn(move || execute_shortcut_action(&s, action));
            let pending = loop {
                if let Some(p) = live.pending_audio.lock().unwrap().take() {
                    break p;
                }
                thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(pending.change, expected);
            assert_eq!(pending.microphone_session, expected_sess);
            let _ = pending.reply.send(IpcResponse::Ok("applied".to_owned()));
            assert!(h.join().unwrap().is_ok());
        };

        expect_audio(
            ShortcutAction::ChatMixTowardGame,
            AudioChange::ChatMix { level: 127 },
            None,
        );
        expect_audio(
            ShortcutAction::ChatMixTowardChat,
            AudioChange::ChatMix { level: 129 },
            None,
        );
        expect_audio(
            ShortcutAction::ChatMixCenter,
            AudioChange::ChatMix { level: 128 },
            None,
        );
        expect_audio(
            ShortcutAction::TogglePlaybackMute,
            AudioChange::PlaybackMute { muted: true },
            None,
        );
        expect_audio(
            ShortcutAction::MuteMicrophone,
            AudioChange::Microphone(MicrophoneChange::Mute(true)),
            Some(mic_session),
        );
        expect_audio(
            ShortcutAction::UnmuteMicrophone,
            AudioChange::Microphone(MicrophoneChange::Mute(false)),
            Some(mic_session),
        );
        expect_audio(
            ShortcutAction::ToggleMicrophoneMute,
            AudioChange::Microphone(MicrophoneChange::Mute(false)),
            Some(mic_session),
        );
        expect_audio(
            ShortcutAction::ToggleSidetone,
            AudioChange::Microphone(MicrophoneChange::Monitoring(true)),
            Some(mic_session),
        );

        // Profile selection shortcut queues SelectSlot without flash writes.
        let s = Arc::clone(&live);
        let h = thread::spawn(move || execute_shortcut_action(&s, ShortcutAction::SelectSlot3));
        let pending_prof = loop {
            if let Some(p) = live.pending_profile.lock().unwrap().take() {
                break p;
            }
            thread::sleep(Duration::from_millis(2));
        };
        assert!(matches!(pending_prof.op, ProfileOp::SelectSlot { slot: 3 }));
        let _ = pending_prof.reply.send(IpcResponse::Ok("selected".to_owned()));
        assert!(h.join().unwrap().is_ok());

        // Saving shortcut config changes must not trigger EQ writes or reverse physical slot in follow mode.
        let mut prev = Config::default();
        prev.set_slot_curve(1, "Music", [2.0; 10]);
        prev.onboard_slot = 1;
        prev.lock_active_profile = false;
        let mut onboard = OnboardProfilesState::unknown();
        onboard.confirmed_active_slot = Some(2);
        onboard.slots[1].hardware_gains_db = Some([-1.0; 10]);
        let mut next = prev.clone();
        next.shortcuts.enabled = true;
        let (writes, explicit) = reconcile_update_config(&prev, Some(&onboard), &mut next, false);
        assert!(writes.is_empty());
        assert_eq!(explicit, None);
        assert_eq!(next.onboard_slot, 2);
        assert!(next.shortcuts.enabled);

        unsafe { CloseHandle(live.wake_event as HANDLE) };
    }

    #[test]
    fn station_button_ipc_validates_firmware_and_payload_allows_sleeping_headset_and_cancels_on_disconnect() {
        // Disconnected station rejects without queuing.
        let offline = make_shared(ConnectionState::Disconnected);
        let resp = request_button_op(&offline, ButtonOp::Refresh);
        assert!(matches!(resp, IpcResponse::Error(_)));
        assert!(offline.pending_button.lock().unwrap().is_none());
        unsafe { CloseHandle(offline.wake_event as HANDLE) };

        // Unsupported MCU firmware rejects write/restore before queuing.
        let old_fw = make_shared(ConnectionState::Active);
        old_fw.daemon_state.lock().unwrap().mcu_fw = Some(24000);
        let resp = request_button_op(
            &old_fw,
            ButtonOp::Write {
                records: crate::buttons::FACTORY_STATION_RECORDS.to_vec(),
            },
        );
        assert!(matches!(resp, IpcResponse::Error(ref m) if m.contains("24000")));
        assert!(old_fw.pending_button.lock().unwrap().is_none());
        unsafe { CloseHandle(old_fw.wake_event as HANDLE) };

        // Invalid payload & key bounds fail before queuing.
        let sleeping = make_shared(ConnectionState::HeadsetSleeping);
        let bad_empty = request_button_op(&sleeping, ButtonOp::Write { records: Vec::new() });
        assert!(matches!(bad_empty, IpcResponse::Error(_)));
        let bad_key = request_button_op(
            &sleeping,
            ButtonOp::RestoreKey {
                key: 7,
                factory: false,
            },
        );
        assert!(matches!(bad_key, IpcResponse::Error(_)));
        assert!(sleeping.pending_button.lock().unwrap().is_none());

        // Station keys live on the USB base station, so HeadsetSleeping accepts a valid request
        // and cancels it cleanly on disconnect without replaying later.
        let worker_shared = Arc::clone(&sleeping);
        let handle = thread::spawn(move || {
            handle_ipc_request(
                &worker_shared,
                0,
                IpcRequest::RestoreStationKey {
                    key: 4,
                    factory: true,
                },
            )
        });
        while sleeping.pending_button.lock().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        invalidate_live_audio(&sleeping, "The base station disconnected");
        let resp = handle.join().unwrap();
        assert!(matches!(resp, IpcResponse::Error(ref m) if m.contains("disconnected")));
        assert!(sleeping.pending_button.lock().unwrap().is_none());
        unsafe { CloseHandle(sleeping.wake_event as HANDLE) };
    }

    // ---- WP-A: EQ headroom and presets ----

    #[test]
    fn toggling_prevent_clipping_rewrites_stored_curves_but_not_a_bypassed_slot() {
        let slots = |writes: &[PendingSlotWrite]| writes.iter().map(|w| w.slot).collect::<Vec<_>>();
        let mut prev = Config {
            prevent_clipping: false,
            ..Config::default()
        };
        prev.set_slot_curve(1, "Music", [2.0; 10]);
        prev.set_slot_curve(2, "Gaming", [-1.0; 10]);

        // Saves that leave the setting alone queue nothing.
        let mut lights = prev.clone();
        lights.lighting.brightness = 70;
        let (writes, _) = reconcile_update_config(&prev, None, &mut lights, false);
        assert!(writes.is_empty());

        // Turning it on queues each stored curve once, as the user drew it; the write lowers it
        // and skips slots whose bytes already match. Slot 3 has no stored curve.
        let mut on = prev.clone();
        on.prevent_clipping = true;
        let (writes, explicit) = reconcile_update_config(&prev, None, &mut on, false);
        assert_eq!(explicit, None);
        assert_eq!(slots(&writes), [1, 2]);
        assert_eq!(writes[0].gains_db, [2.0; 10]);
        assert_eq!(writes[1].gains_db, [-1.0; 10]);
        assert_eq!(on.slot_desired_gains(1), Some([2.0; 10]));

        // With EQ off the active slot plays flat; it is lowered when EQ comes back on.
        let mut bypassed = on.clone();
        bypassed.enabled = false;
        let mut off = bypassed.clone();
        off.prevent_clipping = false;
        let (writes, _) = reconcile_update_config(&bypassed, None, &mut off, false);
        assert_eq!(slots(&writes), [2]);

        // An edit saved together with the toggle writes that slot once, with the new curve.
        let mut both = prev.clone();
        both.prevent_clipping = true;
        both.set_slot_curve(1, "Music", [3.0; 10]);
        let (writes, _) = reconcile_update_config(&prev, None, &mut both, false);
        assert_eq!(slots(&writes), [1, 2]);
        assert_eq!(writes[0].gains_db, [3.0; 10]);
    }

    // ---- WP-E: Station alerts and defaults ----

    #[test]
    fn show_battery_on_station_works_from_the_tray_and_a_shortcut_without_an_alert_switch() {
        let live = make_shared(ConnectionState::Active);
        {
            // "You check the battery" was never turned on, and the lights are off.
            let mut st = live.daemon_state.lock().unwrap();
            st.config.lighting.indicators.battery_check = false;
            st.config.lighting.set_all_off_mode();
            st.battery = Some(BatteryInfoDto {
                charging: false,
                percent: 42,
            });
        }
        // The tray item only needs a live headset with a known charge.
        let mut state = live.daemon_state.lock().unwrap().clone();
        assert!(battery_check_available(&state));
        state.connection = ConnectionState::HeadsetSleeping;
        assert!(!battery_check_available(&state));
        state.connection = ConnectionState::Active;
        state.battery = None;
        assert!(!battery_check_available(&state));

        // The tray item and the shortcut both reach the monitor loop instead of being refused.
        let answer = |shared: &Arc<SharedState>| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(pending) = shared.pending_battery_cue.lock().unwrap().take() {
                    let _ = pending
                        .reply
                        .send(IpcResponse::Ok("Showing battery (42%) on base station".to_owned()));
                    break;
                }
                assert!(Instant::now() < deadline, "the request was refused, not queued");
                thread::sleep(Duration::from_millis(2));
            }
        };
        let s = Arc::clone(&live);
        let tray = thread::spawn(move || request_battery_cue(&s));
        answer(&live);
        assert!(matches!(tray.join().unwrap(), IpcResponse::Ok(_)));

        let s = Arc::clone(&live);
        let shortcut = thread::spawn(move || {
            execute_shortcut_action(&s, ShortcutAction::ShowBatteryOnStation)
        });
        answer(&live);
        assert!(shortcut.join().unwrap().is_ok());
        unsafe { CloseHandle(live.wake_event as HANDLE) };
    }

    // ---- WP-F: Battery and tray ----

    #[test]
    fn the_tray_menu_has_exactly_the_d8_items_in_order() {
        let shared = make_shared(ConnectionState::Active);
        let mut st = shared.daemon_state.lock().unwrap().clone();
        st.microphone = Some(MicrophoneState {
            session: 7,
            muted: false,
            settings: MicrophoneSettings {
                gain: 10,
                monitoring: false,
                sidetone: 0,
            },
        });
        st.battery = Some(BatteryInfoDto {
            charging: false,
            percent: 64,
        });
        let menu = tray_menu(&st, "Cloud Alpha 2 • Slot 1 (Balanced) • 64%", true);
        let texts: Vec<&str> = menu
            .iter()
            .map(|i| if i.flags & MF_SEPARATOR != 0 { "---" } else { i.text.as_str() })
            .collect();
        let version = format!("HyperX EQ {}", env!("CARGO_PKG_VERSION"));
        let slots = [1, 2, 3].map(|s| format!("Slot {s}: {}", st.config.slot_name(s)));
        assert_eq!(
            texts,
            [
                version.as_str(),
                "Cloud Alpha 2 • Slot 1 (Balanced) • 64%",
                "---",
                "Open HyperX EQ",
                "EQ on",
                "---",
                slots[0].as_str(),
                slots[1].as_str(),
                slots[2].as_str(),
                "---",
                "Mute microphone (live)",
                "Show battery on station",
                "---",
                "Start with Windows",
                "---",
                "Quit",
            ]
        );
        let flags = |text: &str| menu.iter().find(|i| i.text == text).unwrap().flags;
        assert_eq!(flags("Show battery on station") & MF_GRAYED, 0);
        assert_ne!(flags("Start with Windows") & MF_CHECKED, 0);
        assert_ne!(flags("EQ on") & MF_CHECKED, 0);

        // Offline: the slots, the microphone and the battery check are grayed out.
        st.connection = ConnectionState::HeadsetSleeping;
        let menu = tray_menu(&st, "Base station ready • Headset sleeping", false);
        let grayed: Vec<&str> = menu
            .iter()
            .filter(|i| i.flags & MF_GRAYED != 0)
            .map(|i| i.text.as_str())
            .collect();
        assert_eq!(grayed.len(), 2 + 3 + 2, "{grayed:?}");
        assert!(grayed.contains(&"Show battery on station"));
        assert!(grayed.contains(&"Microphone status unavailable"));
        assert_eq!(menu.iter().find(|i| i.id == IDM_STARTUP).unwrap().flags & MF_CHECKED, 0);
        // The developer items moved to Settings > Troubleshooting.
        for gone in ["Re-apply EQ now", "Open settings folder", "Open log file"] {
            assert!(menu.iter().all(|i| i.text != gone), "{gone}");
        }
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
    }

    #[test]
    fn the_low_battery_notification_needs_a_live_drop_and_never_replays_on_reconnect() {
        let battery = |percent, charging| BatteryInfo { charging, percent };
        let shared = make_shared(ConnectionState::Reconnecting);
        let set_link = |conn| shared.daemon_state.lock().unwrap().connection = conn;

        // The first reading after the link comes up only sets the level.
        assert!(!observe_battery(&shared, battery(30, false), true));
        set_link(ConnectionState::Active);
        assert!(!observe_battery(&shared, battery(16, false), true));
        assert!(observe_battery(&shared, battery(14, false), true));
        assert!(!observe_battery(&shared, battery(14, false), true));

        // The headset sleeps and comes back still low: no second notification.
        invalidate_live_audio(&shared, "The headset lost its wireless connection");
        assert!(!observe_battery(&shared, battery(13, false), true));
        set_link(ConnectionState::Bypassed);
        assert!(!observe_battery(&shared, battery(12, false), true));

        // Charging re-arms it; the switch in Settings turns it off.
        assert!(!observe_battery(&shared, battery(12, true), true));
        assert!(!observe_battery(&shared, battery(11, false), false));
        assert!(!observe_battery(&shared, battery(25, false), true));

        // Armed, but it ran low while the headset was away: the read after it wakes is no drop.
        set_link(ConnectionState::HeadsetSleeping);
        assert!(!observe_battery(&shared, battery(13, false), true));
        set_link(ConnectionState::Active);
        assert!(!observe_battery(&shared, battery(12, false), true));
        assert!(!observe_battery(&shared, battery(25, true), true));
        assert!(!observe_battery(&shared, battery(25, false), true));
        assert!(observe_battery(&shared, battery(14, false), true));

        // The app starts while the battery is already low: nothing to drop from.
        let fresh = make_shared(ConnectionState::Disconnected);
        assert!(!observe_battery(&fresh, battery(9, false), true));
        fresh.daemon_state.lock().unwrap().connection = ConnectionState::Active;
        assert!(!observe_battery(&fresh, battery(8, false), true));
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
        unsafe { CloseHandle(fresh.wake_event as HANDLE) };
    }

    #[test]
    fn the_tray_tooltip_carries_the_charge_and_the_time_left() {
        let on = BatteryInfo {
            charging: false,
            percent: 64,
        };
        let charging = BatteryInfo {
            charging: true,
            percent: 64,
        };
        assert_eq!(battery_suffix(Some(on), Some(12 * 60)), " • 64%, about 12 h left");
        assert_eq!(battery_suffix(Some(on), None), " • 64%");
        assert_eq!(battery_suffix(Some(charging), Some(600)), " • 64% (charging)");
        assert_eq!(battery_suffix(None, Some(600)), "");
        // The longest usual tooltip still fits the 127 characters Windows shows.
        let tip = format!("HyperX EQ — Slot 3: Warm Immersion{}", battery_suffix(Some(on), Some(290 * 60)));
        assert!(to_wide(&tip).len() < 128, "{tip}");
    }

    /// Pixels of row `y` in an RGBA tray icon.
    fn icon_row(rgba: &[u8], y: usize) -> impl Iterator<Item = [u8; 4]> + '_ {
        rgba[y * TRAY_ICON_SIZE * 4..(y + 1) * TRAY_ICON_SIZE * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
    }

    #[test]
    fn the_tray_icon_draws_a_battery_bar_with_distinct_levels() {
        let icon = |percent: Option<u8>, charging: bool| {
            tray_icon_rgba(TrayIconKey {
                color: TrayColor::Green,
                battery: percent.map(|p| BatteryBar::of(p, charging)),
            })
        };
        // A row through the middle of the bar.
        let row = 28;
        let lit = |rgba: &[u8], is: fn([u8; 4]) -> bool| icon_row(rgba, row).filter(|&p| is(p)).count();
        let silver = |p: [u8; 4]| p[0] > 200 && p[1] > 200 && p[2] > 200 && p[3] > 200;
        let red = |p: [u8; 4]| p[0] > 180 && p[1] < 110 && p[2] < 110 && p[3] > 200;
        let green = |p: [u8; 4]| p[1] > 150 && p[0] < 90 && p[3] > 200;

        let none = icon(None, false);
        let levels: Vec<usize> = [20, 40, 60, 80, 100]
            .into_iter()
            .map(|p| lit(&icon(Some(p), false), silver))
            .collect();
        assert_eq!(lit(&none, silver), 0, "no bar without a connected headset");
        assert!(levels.windows(2).all(|w| w[0] < w[1]), "{levels:?}");
        assert!(levels[4] >= 13, "{levels:?}");
        // 10 % steps: 54 % and 50 % look the same, 56 % fills one more step.
        assert_eq!(icon(Some(54), false), icon(Some(50), false));
        assert_ne!(icon(Some(56), false), icon(Some(50), false));

        // Below 15 % it is red, while charging green; even a nearly empty bar shows two pixels.
        let low = icon(Some(6), false);
        assert!(lit(&low, red) >= 2 && lit(&low, silver) == 0, "{}", lit(&low, red));
        let charging = icon(Some(6), true);
        assert!(lit(&charging, green) >= 2 && lit(&charging, red) == 0);
        assert!(lit(&icon(Some(14), false), red) >= 2);
        assert_eq!(lit(&icon(Some(15), false), red), 0);

        // The bar leaves the status dot and the headphones alone.
        let full = icon(Some(100), false);
        let at = |rgba: &[u8], x: usize, y: usize| rgba[(y * TRAY_ICON_SIZE + x) * 4..][..4].to_vec();
        assert_eq!(at(&full, 25, 25), at(&none, 25, 25), "status dot");
        // The track starts at row 25; its soft edge reaches into row 24.
        for y in 0..24 {
            assert!(icon_row(&full, y).eq(icon_row(&none, y)), "row {y} changed");
        }
    }

    // ---- WP-I: Per-game slots ----

    use crate::autoswitch::{AutoSwitch, Event};

    /// A daemon with per-game slots on, `game.exe` on Slot 2, and the headset playing Slot 1.
    fn shared_with_game_rule(connection: ConnectionState) -> Arc<SharedState> {
        let shared = make_shared(connection);
        {
            let mut st = shared.daemon_state.lock().unwrap();
            st.config.auto_slots.enabled = true;
            st.config.auto_slots.add("game.exe", 2);
            st.onboard_profiles.as_mut().unwrap().confirmed_active_slot = Some(1);
        }
        shared
    }

    fn game_in_front(pid: u32) -> Event {
        Event::Foreground {
            pid,
            exe: "Game.EXE".to_owned(),
        }
    }

    /// One event as the worker runs it. A switch must reach the monitor as a SelectSlot request,
    /// which this answers with the headset playing that slot.
    fn auto_step(shared: &Arc<SharedState>, rules: &mut AutoSwitch, event: Event) -> Option<u8> {
        let slot = rules.handle(&event, &auto_slot_view(shared))?;
        let worker_shared = Arc::clone(shared);
        let worker = thread::spawn(move || auto_select_slot(&worker_shared, slot));
        let deadline = Instant::now() + Duration::from_secs(5);
        let pending = loop {
            if let Some(pending) = shared.pending_profile.lock().unwrap().take() {
                break pending;
            }
            assert!(Instant::now() < deadline, "the switch was refused, not queued");
            thread::sleep(Duration::from_millis(5));
        };
        assert!(
            matches!(pending.op, ProfileOp::SelectSlot { slot: s } if s == slot),
            "{:?}",
            pending.op
        );
        let answer = {
            let mut st = shared.daemon_state.lock().unwrap();
            st.onboard_profiles.as_mut().unwrap().confirmed_active_slot = Some(slot);
            st.clone()
        };
        pending.reply.send(IpcResponse::State(Box::new(answer))).unwrap();
        assert!(matches!(worker.join().unwrap(), IpcResponse::State(_)));
        Some(slot)
    }

    #[test]
    fn per_game_slots_switch_only_through_select_slot_and_restore_when_the_game_exits() {
        let shared = shared_with_game_rule(ConnectionState::Active);
        let config_before = shared.daemon_state.lock().unwrap().config.clone();
        let mut rules = AutoSwitch::default();
        assert_eq!(auto_step(&shared, &mut rules, game_in_front(4100)), Some(2));
        let browser = Event::Foreground {
            pid: 4200,
            exe: "browser.exe".to_owned(),
        };
        assert_eq!(auto_step(&shared, &mut rules, browser.clone()), None);
        assert_eq!(auto_step(&shared, &mut rules, Event::Exited { pid: 4100 }), Some(1));

        // The slot the station reports is the one that counts: after a wheel turn to Slot 3
        // the game's exit leaves Slot 3 playing.
        assert_eq!(auto_step(&shared, &mut rules, game_in_front(4101)), Some(2));
        shared
            .daemon_state
            .lock()
            .unwrap()
            .onboard_profiles
            .as_mut()
            .unwrap()
            .confirmed_active_slot = Some(3);
        assert_eq!(auto_step(&shared, &mut rules, browser), None);
        assert_eq!(auto_step(&shared, &mut rules, Event::Exited { pid: 4101 }), None);

        // Selecting writes nothing: no slot write queued, no config change, no explicit select.
        assert!(shared.deferred_slot_writes.lock().unwrap().iter().all(Option::is_none));
        assert_eq!(*shared.explicit_select_slot.lock().unwrap(), None);
        assert_eq!(shared.daemon_state.lock().unwrap().config, config_before);
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
    }

    #[test]
    fn per_game_slots_switch_nothing_while_offline_or_switched_off() {
        for connection in [
            ConnectionState::HeadsetSleeping,
            ConnectionState::Reconnecting,
            ConnectionState::NotResponding,
            ConnectionState::Disconnected,
        ] {
            let shared = shared_with_game_rule(connection);
            let mut rules = AutoSwitch::default();
            assert_eq!(rules.handle(&game_in_front(4100), &auto_slot_view(&shared)), None);
            // A switch asked for anyway is refused before anything is queued.
            assert!(matches!(auto_select_slot(&shared, 2), IpcResponse::Error(_)));
            assert!(shared.pending_profile.lock().unwrap().is_none(), "{connection:?}");
            unsafe { CloseHandle(shared.wake_event as HANDLE) };
        }

        // Off by default: a rule alone switches nothing and needs no foreground hook. The
        // station's slot is unknown here, so the configured one is taken as playing.
        let shared = make_shared(ConnectionState::Active);
        shared.daemon_state.lock().unwrap().config.auto_slots.add("game.exe", 2);
        let view = auto_slot_view(&shared);
        assert!(!view.settings.enabled && !view.settings.is_active());
        assert_eq!((view.current, view.live), (1, true));
        assert_eq!(AutoSwitch::default().handle(&game_in_front(4100), &view), None);
        assert!(shared.pending_profile.lock().unwrap().is_none());
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
    }

    // ---- Review wave 2: per-game slots and EQ off ----

    #[test]
    fn per_game_slots_leave_the_slot_alone_while_eq_is_off() {
        // With EQ off the active slot is flat; selecting another slot would turn EQ back on and
        // write the flat slot's curve back to flash, so a game in front switches nothing.
        for connection in [ConnectionState::Bypassed, ConnectionState::Active] {
            let shared = shared_with_game_rule(connection);
            shared.daemon_state.lock().unwrap().config.enabled = false;
            let mut rules = AutoSwitch::default();
            assert_eq!(auto_step(&shared, &mut rules, game_in_front(4100)), None, "{connection:?}");
            assert!(shared.pending_profile.lock().unwrap().is_none());
            unsafe { CloseHandle(shared.wake_event as HANDLE) };
        }

        // EQ turned off while the game plays its slot: its exit restores nothing either.
        let shared = shared_with_game_rule(ConnectionState::Active);
        let mut rules = AutoSwitch::default();
        assert_eq!(auto_step(&shared, &mut rules, game_in_front(4100)), Some(2));
        shared.daemon_state.lock().unwrap().config.enabled = false;
        assert_eq!(auto_step(&shared, &mut rules, Event::Exited { pid: 4100 }), None);
        // EQ on again, on Slot 1: the game coming to the front switches as before.
        {
            let mut st = shared.daemon_state.lock().unwrap();
            st.config.enabled = true;
            st.onboard_profiles.as_mut().unwrap().confirmed_active_slot = Some(1);
        }
        assert_eq!(auto_step(&shared, &mut rules, game_in_front(4101)), Some(2));
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
    }
}

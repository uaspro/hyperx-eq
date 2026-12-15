//! Native Win32 system tray icon, USB hotplug & power-resume listener, local IPC server,
//! and zero-CPU HID monitor (sole HID owner).
//!
//! - `monitor`: the background HID monitor loop: connection and recovery, one sync pass per
//!   wake-up (`monitor::pass`) and the wait for headset notifications (`monitor::events`).
//! - `requests`: IPC requests and the request queues the monitor serves.
//! - `state`: `DaemonState` and tray status updates, battery bookkeeping.
//! - `window`, `menu`, `icon`: the hidden tray window, its context menu and its icon.
//! - `hotkeys`: global shortcuts. `auto_slots`: per-game slots.

mod auto_slots;
mod hotkeys;
mod icon;
pub(super) mod menu;
mod monitor;
mod requests;
mod state;
mod window;

pub use icon::sample_app_icon_rgba;

use auto_slots::{auto_select_slot, auto_slot_view, sync_auto_slots_hook};
use hotkeys::reload_hotkeys;
use icon::TrayIcons;
use monitor::monitor_loop;
use requests::handle_ipc_request;
use window::{
    add_or_update_tray_icon, register_hid_device_notifications, remove_tray_icon, wnd_proc,
};

use crate::autoswitch::{self, ForegroundHook, Inbox};
use crate::battery::BatteryWatch;
use crate::config::Config;
use crate::engine::AudioChange;
use crate::indicators::CueEvent;
use crate::ipc::{
    ConnectionState, DaemonState, IpcResponse, OnboardProfilesState, serve_pipe,
    wake_pipe_for_shutdown,
};
use crate::profiles::PendingSlotWrite;
use crate::protocol::{GENERAL_KEY_RECORD_LEN, ONBOARD_EQ_SLOT_COUNT};
use crate::shortcuts::{HotkeyManager, ShortcutsRuntimeState, Win32HotkeyBackend};
use crate::startup::{is_startup_enabled, to_wide};
use crate::{log_info, log_warn};

use std::cell::RefCell;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_sys::Win32::UI::Shell::NIM_ADD;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, FindWindowW, GWLP_USERDATA, GetMessageW, MSG,
    RegisterClassW, RegisterWindowMessageW, SW_RESTORE, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, UnregisterDeviceNotification, WM_APP,
    WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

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

/// Run the Win32 system tray daemon + zero-CPU background HID monitor + Named Pipe IPC server.
pub fn run_tray_app(initial_config: Config, open_ui_on_start: bool) -> Result<(), String> {
    let wake_event = unsafe { CreateEventW(null(), 0, 0, null()) };
    if wake_event.is_null() {
        return Err("Failed to create Win32 wake event".to_string());
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let shared = new_shared_state(&initial_config, &stop_flag, wake_event);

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

/// The state the tray window, the monitor and the IPC server share, before the headset is found.
fn new_shared_state(
    initial_config: &Config,
    stop_flag: &Arc<AtomicBool>,
    wake_event: HANDLE,
) -> Arc<SharedState> {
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

    Arc::new(SharedState {
        status: Mutex::new(MonitorStatus::initial(initial_config)),
        daemon_state: Mutex::new(initial_daemon_state),
        stop_flag: Arc::clone(stop_flag),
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

#[cfg(test)]
mod tests {
    use super::*;
    use super::hotkeys::execute_shortcut_action;
    use super::icon::{BatteryBar, TRAY_ICON_SIZE, TrayIconKey, tray_icon_rgba};
    use super::menu::{battery_check_available, tray_menu, tray_microphone_action};
    use super::monitor::retry_delay;
    use super::requests::{
        invalidate_live_audio, reconcile_update_config, reject_pending_audio,
        request_audio_change, request_battery_cue, request_button_op, request_preview_cue,
        request_profile_op,
    };
    use super::state::{battery_suffix, new_microphone_session, observe_battery, update_audio_state};
    use crate::engine::MicrophoneChange;
    use crate::ipc::{BatteryInfoDto, IpcRequest, MicrophoneState};
    use crate::protocol::{BatteryInfo, GenericAudioSettings, MicrophoneSettings, PromptSoundMode};
    use crate::shortcuts::ShortcutAction;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MF_CHECKED, MF_GRAYED, MF_SEPARATOR};

    #[test]
    fn retries_back_off_to_once_a_minute() {
        let secs: Vec<u64> = (1..=7).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(secs, [2, 5, 15, 30, 60, 60, 60]);
    }

    #[test]
    fn a_pass_that_finds_the_headset_away_schedules_no_next_pass() {
        use super::state::{WAIT_FOR_HEADSET_MS, apply_sync_outcome_to_state};
        let outcome = |rf_connected| crate::profiles::ProfileSyncOutcome {
            snapshot: crate::engine::HeadsetSnapshot {
                info: crate::protocol::DeviceInfo {
                    serial: "TEST0001".to_owned(),
                    mcu_fw: 24873,
                    headset_fw: 0x3129,
                },
                rf_connected,
                audio_settings: None,
                active_slot: None,
                all_slots: [None, None, None],
                battery: None,
                prompt_mode: None,
                led_brightness: None,
            },
            profiles: OnboardProfilesState::unknown(),
            bands_written: 0,
            slot_switched: false,
            prompt_updated: false,
            config_changed: false,
        };
        let shared = make_shared(ConnectionState::Active);
        let cfg = Config::default();
        let (mut battery, mut prompt, mut brightness, mut synced) = (None, None, None, None);
        let mut apply = |rf_connected| {
            apply_sync_outcome_to_state(
                &shared,
                0,
                &cfg,
                &outcome(rf_connected),
                &mut battery,
                &mut prompt,
                &mut brightness,
                &mut synced,
            )
        };

        // Asking the station about an absent headset on a timer is what hung it.
        assert_eq!(apply(false), WAIT_FOR_HEADSET_MS);
        assert_eq!(WAIT_FOR_HEADSET_MS, u32::MAX, "no timeout at all");
        assert_eq!(
            shared.daemon_state.lock().unwrap().connection,
            ConnectionState::HeadsetSleeping
        );
        // A connected headset is still checked once a minute.
        assert_eq!(apply(true), 60_000);
        unsafe { CloseHandle(shared.wake_event as HANDLE) };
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

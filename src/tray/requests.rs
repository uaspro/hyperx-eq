//! IPC requests from the window and the command line, and the request queues the monitor loop
//! serves.

use super::{
    AUDIO_REPLY_LIMIT, AUDIO_START_LIMIT, BUTTON_OP_REPLY_LIMIT, ButtonOp, PAUSE_LIMIT,
    PROFILE_OP_REPLY_LIMIT, PendingAudio, PendingBatteryCue, PendingButtonOp, PendingProfileOp,
    ProfileOp, SharedState, WM_AUTO_SLOTS, WM_QUIT_DAEMON, WM_RELOAD_HOTKEYS, WM_SHOW_UI,
};
use crate::buttons::{StationButtonTable, hardware_remap_status};
use crate::config::{Config, import_preset_from_ngenuity, ngenuity_preferences_path};
use crate::engine::AudioChange;
use crate::indicators::CueEvent;
use crate::ipc::{ConnectionState, DaemonState, IpcRequest, IpcResponse, OnboardProfilesState};
use crate::profiles::PendingSlotWrite;
use crate::protocol::{ONBOARD_EQ_SLOT_COUNT, STATION_BUTTON_COUNT};
use crate::startup::{install_startup, is_startup_enabled, uninstall_startup};

use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

pub(super) fn handle_ipc_request(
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
        IpcRequest::UpdateConfig { config, force } => {
            update_config(shared, hwnd_usize, config, force)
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
        IpcRequest::PauseStation { paused } => pause_station(shared, paused),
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
        IpcRequest::ImportNgenuity { preset_name } => import_ngenuity(shared, preset_name),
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

/// Save the config the window sent, queue the slot writes it needs and wake the monitor.
fn update_config(
    shared: &SharedState,
    hwnd_usize: usize,
    mut config: Box<Config>,
    force: bool,
) -> IpcResponse {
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

/// Let go of the base station while the window restarts it, or take it back.
fn pause_station(shared: &SharedState, paused: bool) -> IpcResponse {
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

/// Import a preset from NGENUITY into the active slot and queue its write.
fn import_ngenuity(shared: &SharedState, preset_name: String) -> IpcResponse {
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

pub(super) fn request_audio_change(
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

pub(super) fn audio_request_is_current(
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

pub(super) fn reconcile_update_config(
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

pub(super) fn request_profile_op(shared: &SharedState, op: ProfileOp) -> IpcResponse {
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

pub(super) fn reject_pending_profile(shared: &SharedState, message: &str) {
    if let Some(pending) = shared.pending_profile.lock().unwrap().take() {
        let _ = pending.reply.send(IpcResponse::Error(message.to_owned()));
    }
}

pub(super) fn reject_pending_battery_cue(shared: &SharedState, message: &str) {
    if let Some(pending) = shared.pending_battery_cue.lock().unwrap().take() {
        let _ = pending.reply.send(IpcResponse::Error(message.to_owned()));
    }
}

pub(super) fn reject_pending_button(shared: &SharedState, message: &str) {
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

pub(super) fn request_button_op(shared: &SharedState, op: ButtonOp) -> IpcResponse {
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

pub(super) fn request_battery_cue(shared: &SharedState) -> IpcResponse {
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
pub(super) fn request_preview_cue(shared: &SharedState, cue: CueEvent) -> IpcResponse {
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

pub(super) fn reject_pending_audio(shared: &SharedState, message: &str) {
    if let Some(pending) = shared.pending_audio.lock().unwrap().take() {
        let _ = pending.reply.send(IpcResponse::Error(message.to_owned()));
    }
}

pub(super) fn invalidate_live_audio(shared: &SharedState, message: &str) {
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

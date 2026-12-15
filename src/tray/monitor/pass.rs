//! One sync pass: confirm the base station answers, serve the requests queued for it, then sync
//! the lights and the EQ.

use super::{Monitor, PassResult, sync_indicators};
use crate::battery::BatteryWatch;
use crate::buttons::{
    ButtonProtocolError, StationButtonTable, hardware_remap_status, load_button_backup,
    read_station_assignments, restore_all_station_keys, restore_station_key,
    write_station_assignments,
};
use crate::config::Config;
use crate::engine::{AudioChange, EngineError, query_battery, query_device_info, set_audio};
use crate::hid::{HidDevice, HidError};
use crate::ipc::{BatteryInfoDto, ConnectionState, IpcResponse, StationButtonsState};
use crate::profiles::PendingSlotWrite;
use crate::protocol::{DeviceInfo, playback_volume_raw_to_percent};
use crate::tray::requests::{audio_request_is_current, invalidate_live_audio};
use crate::tray::state::{
    apply_sync_outcome_to_state, record_battery, unix_now, update_audio_state,
};
use crate::tray::{ButtonOp, ProfileOp};
use crate::{log_error, log_info, log_warn};

use std::ops::ControlFlow;
use std::time::Instant;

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

impl Monitor {
    /// One pass over the base station. Ends early with `Ok(None)` when a request it served left
    /// nothing else to sync.
    pub(super) fn sync_pass(
        &mut self,
        dev: &mut HidDevice,
        cfg: &mut Config,
        force: bool,
        explicit_select: Option<u8>,
        station_responded: &mut bool,
    ) -> PassResult {
        // Confirm the control endpoint responds before sending any writes, especially on reopen.
        let info = query_device_info(dev)?;
        *station_responded = true;
        self.station_timeouts = 0;
        self.last_device_info = Some(info.clone());
        {
            let mut st = self.shared.daemon_state.lock().unwrap();
            st.station_reads = st.station_reads.wrapping_add(1);
            if st.serial.as_deref() != Some(info.serial.as_str()) {
                self.last_battery = None;
                self.last_prompt = None;
                self.last_brightness = None;
                self.last_synced_config = None;
                self.controller.reset_connection(true);
                self.indicators.on_usb_disconnected();
                st.battery = None;
                st.battery_minutes_left = None;
                *self.shared.battery_watch.lock().unwrap() = BatteryWatch::default();
                st.playback_volume = None;
                st.playback_muted = None;
                st.chat_mix_level = None;
                st.microphone = None;
                st.prompt_mode = None;
                st.led_brightness = None;
                st.last_sync_unix_seconds = None;
                st.station_buttons = None;
                st.connection = ConnectionState::Reconnecting;
                self.station_buttons_loaded = false;
            }
            st.serial = Some(info.serial.clone());
            st.mcu_fw = Some(info.mcu_fw);
            st.headset_fw = Some(info.headset_fw);
        }

        // Read onboard station button assignments once per USB connection (read-only; never auto-writes).
        if !self.station_buttons_loaded {
            match read_station_buttons_state(dev, &info, &self.backup_dir) {
                Ok(btn_state) => {
                    self.indicators.set_station_buttons(Some(&btn_state));
                    if let Ok(mut st) = self.shared.daemon_state.lock() {
                        st.station_buttons = Some(btn_state);
                    }
                    self.station_buttons_loaded = true;
                }
                Err(ButtonProtocolError::Disconnected) => {
                    invalidate_live_audio(&self.shared, "The base station disconnected");
                    return Err(EngineError::Hid(HidError::Disconnected));
                }
                Err(e) => {
                    log_warn!("Initial station button read failed: {e}");
                    self.station_buttons_loaded = true;
                }
            }
        }

        // Play a preview the app asked for. Only the base station is needed for this.
        let preview = self.shared.pending_preview.lock().unwrap().take();
        if let Some(cue) = preview {
            self.indicators.preview_cue(cue, Instant::now());
            if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                dev,
                &mut self.indicators,
                &cfg.lighting,
                &mut self.last_brightness,
                &self.shared,
            ) {
                invalidate_live_audio(&self.shared, "The base station disconnected");
                return Err(EngineError::Hid(HidError::Disconnected));
            }
        }

        let handled_audio = match self.serve_audio_request(dev, cfg) {
            ControlFlow::Continue(handled) => handled,
            ControlFlow::Break(done) => return done,
        };
        if let ControlFlow::Break(done) = self.serve_profile_request(dev, cfg, &info) {
            return done;
        }
        if let ControlFlow::Break(done) =
            self.serve_button_request(dev, cfg, &info, force, explicit_select)
        {
            return done;
        }
        if let ControlFlow::Break(done) = self.serve_battery_cue(dev, cfg, force, explicit_select) {
            return done;
        }

        // Fast path: live audio edit with unchanged config and lighting needs no full EQ re-sync.
        if handled_audio
            && !force
            && explicit_select.is_none()
            && !self.controller.has_pending_writes()
            && self.last_synced_config.as_ref() == Some(&*cfg)
            && self.shared.daemon_state.lock().unwrap().connection.audio_is_live()
        {
            return Ok(None);
        }

        // Lights belong to the station and can be set while the headset sleeps.
        // `sync_indicators` diffs against the last written frame so idle passes write 0 packets.
        match sync_indicators(
            dev,
            &mut self.indicators,
            &cfg.lighting,
            &mut self.last_brightness,
            &self.shared,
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
        self.controller
            .sync(dev, cfg, &info, &self.backup_dir, force, explicit_select)
            .map(Some)
    }

    /// Apply a queued volume, mix or microphone change. `Continue(true)` when it was applied.
    fn serve_audio_request(
        &mut self,
        dev: &mut HidDevice,
        cfg: &Config,
    ) -> ControlFlow<PassResult, bool> {
        let mut handled_audio = false;
        let pending = self.shared.pending_audio.lock().unwrap().take();
        if let Some(pending) = pending {
            let response = if Instant::now() >= pending.start_before
                || self.shared.resumed_at.lock().unwrap().is_some()
                || self.shared.paused_until.lock().unwrap().is_some()
            {
                IpcResponse::Error("The headset was not available for the audio change".to_owned())
            } else if let Err(message) =
                audio_request_is_current(&self.shared, pending.change, pending.microphone_session)
            {
                IpcResponse::Error(message.to_owned())
            } else {
                match set_audio(dev, pending.change) {
                    Ok(audio) => {
                        handled_audio = true;
                        let now = Instant::now();
                        let prev_mix = self.shared.daemon_state.lock().unwrap().chat_mix_level;
                        let prev_vol = self.shared.daemon_state.lock().unwrap().playback_volume;
                        let new_vol = playback_volume_raw_to_percent(audio.playback_level);
                        let mut st = self.shared.daemon_state.lock().unwrap();
                        update_audio_state(&mut st, &audio);
                        let snapshot = st.clone();
                        drop(st);

                        self.indicators.on_live_audio_confirmed(&audio, &cfg.lighting, now);
                        match pending.change {
                            AudioChange::PlaybackVolume { .. } if prev_vol != Some(new_vol) => {
                                self.indicators.on_volume_changed(new_vol, &cfg.lighting, now);
                            }
                            AudioChange::ChatMix { .. }
                                if prev_mix != Some(audio.chat_mix_level) =>
                            {
                                self.indicators.on_chat_mix_changed(
                                    audio.chat_mix_level,
                                    &cfg.lighting,
                                    now,
                                );
                            }
                            _ => {}
                        }
                        if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                            dev,
                            &mut self.indicators,
                            &cfg.lighting,
                            &mut self.last_brightness,
                            &self.shared,
                        ) {
                            invalidate_live_audio(&self.shared, "The base station disconnected");
                            let _ = pending.reply.send(IpcResponse::State(Box::new(snapshot)));
                            return ControlFlow::Break(Err(EngineError::Hid(HidError::Disconnected)));
                        }
                        IpcResponse::State(Box::new(snapshot))
                    }
                    Err(EngineError::Hid(HidError::Disconnected)) => {
                        invalidate_live_audio(&self.shared, "The base station disconnected");
                        let _ = pending
                            .reply
                            .send(IpcResponse::Error("The base station disconnected".to_owned()));
                        return ControlFlow::Break(Err(EngineError::Hid(HidError::Disconnected)));
                    }
                    Err(e) => {
                        log_warn!("Headset audio change failed: {e}");
                        let needs_refresh =
                            matches!(e, EngineError::Hid(_) | EngineError::HeadsetUnavailable)
                                || matches!(pending.change, AudioChange::Microphone(_));
                        if needs_refresh {
                            invalidate_live_audio(
                                &self.shared,
                                "The headset audio state needs to refresh",
                            );
                        }
                        let _ = pending.reply.send(IpcResponse::Error(e.to_string()));
                        if needs_refresh {
                            return ControlFlow::Break(Err(e));
                        }
                        return ControlFlow::Break(Ok(None));
                    }
                }
            };
            let _ = pending.reply.send(response);
        }
        ControlFlow::Continue(handled_audio)
    }

    /// Handle explicit profile IPC commands (SelectSlot, WriteSlot, RestoreBackup).
    fn serve_profile_request(
        &mut self,
        dev: &mut HidDevice,
        cfg: &mut Config,
        info: &DeviceInfo,
    ) -> ControlFlow<PassResult> {
        let pending_profile = self.shared.pending_profile.lock().unwrap().take();
        if let Some(pending_profile) = pending_profile {
            if Instant::now() >= pending_profile.start_before
                || self.shared.resumed_at.lock().unwrap().is_some()
                || self.shared.paused_until.lock().unwrap().is_some()
            {
                let _ = pending_profile.reply.send(IpcResponse::Error(
                    "The headset was not available for the onboard profile change".to_owned(),
                ));
            } else {
                let op_result = match pending_profile.op {
                    ProfileOp::SelectSlot { slot } => {
                        self.controller.select_slot(dev, cfg, info, &self.backup_dir, slot)
                    }
                    ProfileOp::WriteSlot {
                        slot,
                        name,
                        gains_db,
                        activate,
                        force: force_slot,
                    } => self.controller.write_slot(
                        dev,
                        cfg,
                        info,
                        &self.backup_dir,
                        PendingSlotWrite {
                            slot,
                            name,
                            gains_db,
                            force: force_slot,
                        },
                        activate,
                    ),
                    ProfileOp::RestoreBackup => {
                        match self.controller.restore_backup(dev, cfg, info, &self.backup_dir) {
                            Ok(restored) => {
                                if let Err(e) = cfg.save() {
                                    log_error!("Failed to save restored config: {e}");
                                }
                                let profiles = self.controller.state_snapshot(cfg, true);
                                let outcome = crate::profiles::ProfileSyncOutcome {
                                    snapshot: crate::engine::HeadsetSnapshot {
                                        info: info.clone(),
                                        rf_connected: true,
                                        audio_settings: Some(restored.audio),
                                        active_slot: restored.restored_slots
                                            [cfg.onboard_slot as usize - 1]
                                            .clone(),
                                        all_slots: restored.restored_slots,
                                        battery: self.last_battery,
                                        prompt_mode: self.last_prompt,
                                        led_brightness: self.last_brightness,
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
                            &self.shared,
                            self.hwnd_usize,
                            cfg,
                            &outcome,
                            &mut self.last_battery,
                            &mut self.last_prompt,
                            &mut self.last_brightness,
                            &mut self.last_synced_config,
                        );
                        let now = Instant::now();
                        if outcome.snapshot.rf_connected {
                            if let Some(audio) = &outcome.snapshot.audio_settings {
                                self.indicators.on_live_audio_confirmed(audio, &cfg.lighting, now);
                            }
                            self.indicators.on_profile_confirmed(
                                outcome.profiles.active_cue,
                                &cfg.lighting,
                                now,
                            );
                            if let Some(b) = outcome.snapshot.battery {
                                self.indicators.on_battery_observed(b, &cfg.lighting, now);
                            }
                        } else {
                            self.indicators.on_rf_disconnected(&cfg.lighting, now);
                        }
                        let _ = sync_indicators(
                            dev,
                            &mut self.indicators,
                            &cfg.lighting,
                            &mut self.last_brightness,
                            &self.shared,
                        );
                        let st = self.shared.daemon_state.lock().unwrap().clone();
                        let _ = pending_profile.reply.send(IpcResponse::State(Box::new(st)));
                        return ControlFlow::Break(Ok(None));
                    }
                    Err(EngineError::Hid(HidError::Disconnected)) => {
                        invalidate_live_audio(&self.shared, "The base station disconnected");
                        let _ = pending_profile.reply.send(IpcResponse::Error(
                            "The base station disconnected".to_owned(),
                        ));
                        return ControlFlow::Break(Err(EngineError::Hid(HidError::Disconnected)));
                    }
                    Err(e) => {
                        log_warn!("Onboard profile operation failed: {e}");
                        let profiles = self.controller.state_snapshot(cfg, true);
                        if let Ok(mut st) = self.shared.daemon_state.lock() {
                            st.onboard_profiles = Some(profiles);
                        }
                        let _ = pending_profile
                            .reply
                            .send(IpcResponse::Error(e.to_string()));
                        return ControlFlow::Break(Ok(None));
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Handle explicit station button IPC commands (Write, RestoreKey, RestoreAll, Refresh).
    /// These live on the USB base station MCU and work even while the headset is sleeping.
    fn serve_button_request(
        &mut self,
        dev: &mut HidDevice,
        cfg: &Config,
        info: &DeviceInfo,
        force: bool,
        explicit_select: Option<u8>,
    ) -> ControlFlow<PassResult> {
        let pending_button = self.shared.pending_button.lock().unwrap().take();
        if let Some(pending_button) = pending_button {
            if Instant::now() >= pending_button.start_before
                || self.shared.resumed_at.lock().unwrap().is_some()
                || self.shared.paused_until.lock().unwrap().is_some()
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
                            &self.backup_dir,
                            &info.serial,
                            &table,
                        )
                        .map(|(confirmed, backup)| (confirmed, Some(backup)))
                    }
                    ButtonOp::RestoreKey { key, factory } => restore_station_key(
                        dev,
                        Some(info.mcu_fw),
                        &self.backup_dir,
                        &info.serial,
                        key,
                        factory,
                    )
                    .map(|(confirmed, backup)| (confirmed, Some(backup))),
                    ButtonOp::RestoreAll { factory } => restore_all_station_keys(
                        dev,
                        Some(info.mcu_fw),
                        &self.backup_dir,
                        &info.serial,
                        factory,
                    )
                    .map(|(confirmed, backup)| (confirmed, Some(backup))),
                    ButtonOp::Refresh => {
                        let backup = load_button_backup(&self.backup_dir, &info.serial)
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
                        self.indicators.set_station_buttons(Some(&buttons));
                        let snapshot = {
                            let mut st = self.shared.daemon_state.lock().unwrap();
                            st.station_buttons = Some(buttons);
                            st.last_sync_unix_seconds = Some(unix_now());
                            st.clone()
                        };
                        self.station_buttons_loaded = true;
                        let _ = pending_button
                            .reply
                            .send(IpcResponse::State(Box::new(snapshot)));
                        // A remap or restore can move the Mic mute and Sidetone lights.
                        if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                            dev,
                            &mut self.indicators,
                            &cfg.lighting,
                            &mut self.last_brightness,
                            &self.shared,
                        ) {
                            invalidate_live_audio(&self.shared, "The base station disconnected");
                            return ControlFlow::Break(Err(EngineError::Hid(HidError::Disconnected)));
                        }
                        if !force
                            && explicit_select.is_none()
                            && !self.controller.has_pending_writes()
                            && self.last_synced_config.as_ref() == Some(cfg)
                        {
                            return ControlFlow::Break(Ok(None));
                        }
                    }
                    Err(ButtonProtocolError::Disconnected) => {
                        invalidate_live_audio(&self.shared, "The base station disconnected");
                        let _ = pending_button.reply.send(IpcResponse::Error(
                            "The base station disconnected".to_owned(),
                        ));
                        return ControlFlow::Break(Err(EngineError::Hid(HidError::Disconnected)));
                    }
                    Err(e) => {
                        log_warn!("Station button operation failed: {e}");
                        if let Ok(mut st) = self.shared.daemon_state.lock()
                            && let Some(btns) = &mut st.station_buttons
                        {
                            btns.error = Some(e.to_string());
                        }
                        let _ = pending_button
                            .reply
                            .send(IpcResponse::Error(e.to_string()));
                        return ControlFlow::Break(Ok(None));
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Handle on-demand Battery check cue request from the app or tray.
    fn serve_battery_cue(
        &mut self,
        dev: &mut HidDevice,
        cfg: &Config,
        force: bool,
        explicit_select: Option<u8>,
    ) -> ControlFlow<PassResult> {
        let pending_bat = self.shared.pending_battery_cue.lock().unwrap().take();
        if let Some(pending_bat) = pending_bat {
            let live = self.shared.daemon_state.lock().unwrap().connection.audio_is_live();
            let resp = if Instant::now() >= pending_bat.start_before
                || self.shared.resumed_at.lock().unwrap().is_some()
                || self.shared.paused_until.lock().unwrap().is_some()
                || !live
            {
                IpcResponse::Error(
                    "Connect the headset to check battery on the base station".to_owned(),
                )
            } else if let Some(bat) = query_battery(dev).or(self.last_battery) {
                self.last_battery = Some(bat);
                record_battery(&self.shared, self.hwnd_usize, bat, cfg.low_battery_notification);
                if let Ok(mut st) = self.shared.daemon_state.lock() {
                    st.battery = Some(BatteryInfoDto::from(bat));
                    st.last_sync_unix_seconds = Some(unix_now());
                }
                let now = Instant::now();
                self.indicators.on_battery_check(bat.percent, &cfg.lighting, now);
                match sync_indicators(
                    dev,
                    &mut self.indicators,
                    &cfg.lighting,
                    &mut self.last_brightness,
                    &self.shared,
                ) {
                    Ok(()) => IpcResponse::Ok(format!(
                        "Showing battery ({}%) on base station",
                        bat.percent
                    )),
                    Err(EngineError::Hid(HidError::Disconnected)) => {
                        invalidate_live_audio(&self.shared, "The base station disconnected");
                        let _ = pending_bat.reply.send(IpcResponse::Error(
                            "The base station disconnected".to_owned(),
                        ));
                        return ControlFlow::Break(Err(EngineError::Hid(HidError::Disconnected)));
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
                && !self.controller.has_pending_writes()
                && self.last_synced_config.as_ref() == Some(cfg)
            {
                return ControlFlow::Break(Ok(None));
            }
        }
        ControlFlow::Continue(())
    }
}

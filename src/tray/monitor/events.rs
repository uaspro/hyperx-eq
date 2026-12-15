//! Waiting between passes: sleep until a headset notification, the wake signal or a deadline,
//! and handle the notifications that need no full pass.

use super::{Monitor, sync_indicators};
use crate::config::Config;
use crate::engine::{EngineError, read_live_audio};
use crate::hid::{HidDevice, HidError, WaitEvent};
use crate::ipc::{BatteryInfoDto, ConnectionState};
use crate::protocol::{BatteryInfo, CHAT_MIX_MAX, CHAT_MIX_MIN, Notification};
use crate::tray::WM_STATUS_UPDATE;
use crate::tray::requests::invalidate_live_audio;
use crate::tray::state::{
    apply_sync_outcome_to_state, battery_suffix, record_battery, unix_now,
    update_microphone_state,
};
use crate::{log_error, log_info, log_warn};

use std::sync::atomic::Ordering;
use std::time::Instant;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{ResetEvent, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// What the wait loop does after a headset notification.
#[derive(Debug, PartialEq, Eq)]
enum AfterEvent {
    /// Keep waiting.
    KeepWaiting,
    /// Stop waiting and run the next pass.
    NextPass,
    /// The base station is gone: close its handle, then run the next pass.
    StationLost,
}

/// While the headset is away the monitor sends the base station nothing on its own (see
/// `WAIT_FOR_HEADSET_MS`). What a notification does then: `Some(NextPass)` when it shows the
/// headset or the station's controls are in use again, `Some(KeepWaiting)` when it only repeats
/// that the headset is gone, `None` when its usual handler takes it: the link coming back starts
/// the pass there, and the station's own light level needs no query.
fn while_headset_away(notification: &Notification) -> Option<AfterEvent> {
    match notification {
        Notification::RfConnectionChanged { connected: false } => Some(AfterEvent::KeepWaiting),
        Notification::RfConnectionChanged { connected: true }
        | Notification::BrightnessChanged { .. }
        | Notification::Other { .. } => None,
        Notification::BatteryChanged(_)
        | Notification::ChatMixChanged { .. }
        | Notification::PlaybackMuteChanged { .. }
        | Notification::PlaybackLevelChanged { .. }
        | Notification::PlaybackEqChanged { .. }
        | Notification::MicrophoneChanged => Some(AfterEvent::NextPass),
    }
}

impl Monitor {
    /// The last pass found the headset's wireless link down.
    fn headset_away(&self) -> bool {
        self.shared.daemon_state.lock().unwrap().connection == ConnectionState::HeadsetSleeping
    }

    /// Zero-CPU wait on HID input pipe + wake signal + cue expiration deadline. Returns when the
    /// next pass should run.
    pub(super) fn wait_for_events(
        &mut self,
        device: &mut Option<HidDevice>,
        cfg: &mut Config,
        wait_ms: u32,
        hold_deadline: Option<Instant>,
    ) {
        loop {
            if self.shared.stop_flag.load(Ordering::Acquire) {
                break;
            }
            if hold_deadline.is_some_and(|until| Instant::now() >= until) {
                break;
            }
            let Some(dev) = device.as_mut() else {
                break;
            };
            let deadline = self.indicators.next_deadline().into_iter().chain(hold_deadline).min();
            // Round up, so the wait never ends just before the deadline.
            let timeout_ms = deadline.map_or(wait_ms, |until| {
                let left = until.saturating_duration_since(Instant::now());
                (left.as_micros().div_ceil(1000) as u32).min(wait_ms)
            });
            let event = dev.wait_notification_or_signal(self.wake_event, timeout_ms);
            if let Ok(WaitEvent::Notification(n)) = &event
                && self.headset_away()
                && let Some(away) = while_headset_away(n)
            {
                match away {
                    AfterEvent::NextPass => {
                        log_info!("Headset activity while it was away ({n:?}); checking it");
                        break;
                    }
                    _ => continue,
                }
            }
            let next = match event {
                Ok(WaitEvent::Notification(Notification::BatteryChanged(b))) => {
                    self.on_battery_changed(dev, cfg, b)
                }
                Ok(WaitEvent::Notification(Notification::PlaybackLevelChanged { level })) => {
                    self.on_volume_changed(dev, cfg, level)
                }
                Ok(WaitEvent::Notification(Notification::PlaybackMuteChanged { unmuted })) => {
                    let muted = !unmuted;
                    if let Ok(mut st) = self.shared.daemon_state.lock() {
                        st.playback_muted = Some(muted);
                        st.last_sync_unix_seconds = Some(unix_now());
                    }
                    AfterEvent::KeepWaiting
                }
                Ok(WaitEvent::Notification(Notification::ChatMixChanged { level })) => {
                    self.on_chat_mix_changed(dev, cfg, level)
                }
                Ok(WaitEvent::Notification(Notification::MicrophoneChanged)) => {
                    self.on_microphone_changed(dev, cfg)
                }
                Ok(WaitEvent::Notification(Notification::BrightnessChanged { percent })) => {
                    self.last_brightness = Some(percent);
                    if let Ok(mut st) = self.shared.daemon_state.lock() {
                        st.led_brightness = Some(percent);
                    }
                    AfterEvent::KeepWaiting
                }
                Ok(WaitEvent::Notification(Notification::RfConnectionChanged { connected })) => {
                    self.on_rf_changed(dev, cfg, connected)
                }
                Ok(WaitEvent::Notification(Notification::PlaybackEqChanged { eq_index })) => {
                    self.on_slot_changed(dev, cfg, eq_index)
                }
                Ok(WaitEvent::Notification(Notification::Other { .. })) => AfterEvent::KeepWaiting,
                Ok(WaitEvent::WokenBySignal) => {
                    unsafe { ResetEvent(self.wake_event) };
                    AfterEvent::NextPass
                }
                Ok(WaitEvent::Timeout) => self.on_wait_timeout(dev, cfg),
                Err(HidError::Disconnected) => {
                    log_info!("HID read reported disconnect");
                    invalidate_live_audio(&self.shared, "The base station disconnected");
                    AfterEvent::StationLost
                }
                Err(e) => {
                    log_warn!("HID notification wait error: {e}");
                    invalidate_live_audio(
                        &self.shared,
                        "The base station connection needs to refresh",
                    );
                    *device = None;
                    self.controller.reset_connection(false);
                    self.indicators.on_usb_disconnected();
                    self.last_device_info = None;
                    self.last_synced_config = None;
                    break;
                }
            };
            match next {
                AfterEvent::KeepWaiting => continue,
                AfterEvent::NextPass => break,
                AfterEvent::StationLost => {
                    *device = None;
                    self.controller.reset_connection(false);
                    self.indicators.on_usb_disconnected();
                    self.last_device_info = None;
                    self.last_battery = None;
                    self.last_synced_config = None;
                    break;
                }
            }
        }
    }

    /// The headset sent its battery level.
    fn on_battery_changed(
        &mut self,
        dev: &mut HidDevice,
        cfg: &Config,
        b: BatteryInfo,
    ) -> AfterEvent {
        let minutes_left =
            record_battery(&self.shared, self.hwnd_usize, b, cfg.low_battery_notification);
        if self.last_battery != Some(b) {
            self.last_battery = Some(b);
            log_info!("Battery update: {}% (charging={})", b.percent, b.charging);
            if let Ok(mut st) = self.shared.daemon_state.lock() {
                st.battery = Some(BatteryInfoDto::from(b));
                st.last_sync_unix_seconds = Some(unix_now());
            }
            let bat_str = battery_suffix(Some(b), minutes_left);
            let slot_label = cfg.slot_name(cfg.onboard_slot);
            if let Ok(mut guard) = self.shared.status.lock() {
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
            unsafe { PostMessageW(self.hwnd_usize as HWND, WM_STATUS_UPDATE, 0, 0) };
        }
        if self.indicators.on_battery_observed(b, &cfg.lighting, Instant::now()) {
            match sync_indicators(
                dev,
                &mut self.indicators,
                &cfg.lighting,
                &mut self.last_brightness,
                &self.shared,
            ) {
                Ok(()) => {}
                Err(EngineError::Hid(HidError::Disconnected)) => {
                    invalidate_live_audio(&self.shared, "The base station disconnected");
                    return AfterEvent::StationLost;
                }
                Err(e) => {
                    log_warn!("Showing battery indicator failed: {e}");
                }
            }
        }
        AfterEvent::KeepWaiting
    }

    /// The headset volume changed.
    fn on_volume_changed(&mut self, dev: &mut HidDevice, cfg: &Config, level: u8) -> AfterEvent {
        if let Ok(mut st) = self.shared.daemon_state.lock() {
            st.playback_volume = Some(level);
            st.last_sync_unix_seconds = Some(unix_now());
        }
        if self.indicators.on_volume_changed(level, &cfg.lighting, Instant::now()) {
            match sync_indicators(
                dev,
                &mut self.indicators,
                &cfg.lighting,
                &mut self.last_brightness,
                &self.shared,
            ) {
                Ok(()) => {}
                Err(EngineError::Hid(HidError::Disconnected)) => {
                    log_info!("Base station disconnected while showing the volume");
                    invalidate_live_audio(&self.shared, "The base station disconnected");
                    return AfterEvent::StationLost;
                }
                Err(e) => {
                    log_warn!("Showing the volume on the station failed: {e}");
                }
            }
        }
        AfterEvent::KeepWaiting
    }

    /// The Game/Chat mix changed. A value out of range needs a full pass to refresh.
    fn on_chat_mix_changed(&mut self, dev: &mut HidDevice, cfg: &Config, level: u8) -> AfterEvent {
        if (CHAT_MIX_MIN..=CHAT_MIX_MAX).contains(&level) {
            if let Ok(mut st) = self.shared.daemon_state.lock() {
                st.chat_mix_level = Some(level);
                st.last_sync_unix_seconds = Some(unix_now());
            }
            if self.indicators.on_chat_mix_changed(level, &cfg.lighting, Instant::now()) {
                match sync_indicators(
                    dev,
                    &mut self.indicators,
                    &cfg.lighting,
                    &mut self.last_brightness,
                    &self.shared,
                ) {
                    Ok(()) => {}
                    Err(EngineError::Hid(HidError::Disconnected)) => {
                        invalidate_live_audio(&self.shared, "The base station disconnected");
                        return AfterEvent::StationLost;
                    }
                    Err(e) => {
                        log_warn!("Showing Game/Chat mix indicator failed: {e}");
                    }
                }
            }
            return AfterEvent::KeepWaiting;
        }
        // Ambiguous value: break to refresh full generic audio state from the headset.
        AfterEvent::NextPass
    }

    /// Something about the microphone changed: read the live audio state again.
    fn on_microphone_changed(&mut self, dev: &mut HidDevice, cfg: &Config) -> AfterEvent {
        if !self
            .shared
            .daemon_state
            .lock()
            .unwrap()
            .connection
            .audio_is_live()
        {
            return AfterEvent::NextPass;
        }
        // This read consumes queued microphone hints through the matching reply.
        // The notice payload itself has no verified polarity or level mapping.
        match read_live_audio(dev) {
            Ok(audio) => {
                dev.discard_microphone_notifications();
                update_microphone_state(
                    &mut self.shared.daemon_state.lock().unwrap(),
                    &audio,
                );
                self.indicators.on_live_audio_confirmed(
                    &audio,
                    &cfg.lighting,
                    Instant::now(),
                );
                match sync_indicators(
                    dev,
                    &mut self.indicators,
                    &cfg.lighting,
                    &mut self.last_brightness,
                    &self.shared,
                ) {
                    Ok(()) => {}
                    Err(EngineError::Hid(HidError::Disconnected)) => {
                        invalidate_live_audio(&self.shared, "The base station disconnected");
                        return AfterEvent::StationLost;
                    }
                    Err(e) => {
                        log_warn!("Updating microphone indicator failed: {e}");
                    }
                }
            }
            Err(e) => {
                log_warn!("Microphone status refresh failed: {e}");
                invalidate_live_audio(
                    &self.shared,
                    "The headset audio state needs to refresh",
                );
                return AfterEvent::NextPass;
            }
        }
        AfterEvent::KeepWaiting
    }

    /// The headset's wireless link came up or went down. Either way the next pass follows.
    fn on_rf_changed(&mut self, dev: &mut HidDevice, cfg: &Config, connected: bool) -> AfterEvent {
        log_info!("Headset wireless RF state changed: connected={connected}");
        if connected {
            unsafe { WaitForSingleObject(self.wake_event, 400) };
        } else {
            invalidate_live_audio(&self.shared, "The headset lost its wireless connection");
            self.indicators.on_rf_disconnected(&cfg.lighting, Instant::now());
            if let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                dev,
                &mut self.indicators,
                &cfg.lighting,
                &mut self.last_brightness,
                &self.shared,
            ) {
                return AfterEvent::StationLost;
            }
        }
        AfterEvent::NextPass
    }

    /// The station wheel picked another slot: follow it, or restore the locked slot.
    fn on_slot_changed(
        &mut self,
        dev: &mut HidDevice,
        cfg: &mut Config,
        eq_index: u8,
    ) -> AfterEvent {
        let Some(info) = self.last_device_info.clone() else {
            return AfterEvent::NextPass;
        };
        // Refresh cfg from shared state in case lock preference changed.
        if let Ok(st) = self.shared.daemon_state.lock() {
            cfg.lock_active_profile = st.config.lock_active_profile;
        }
        match self.controller.handle_physical_slot_change(dev, cfg, &info, &self.backup_dir)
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
                if let Some(audio) = &outcome.snapshot.audio_settings {
                    self.indicators.on_live_audio_confirmed(audio, &cfg.lighting, now);
                }
                self.indicators.on_profile_confirmed(
                    outcome.profiles.active_cue,
                    &cfg.lighting,
                    now,
                );
                match sync_indicators(
                    dev,
                    &mut self.indicators,
                    &cfg.lighting,
                    &mut self.last_brightness,
                    &self.shared,
                ) {
                    Ok(()) => {}
                    Err(EngineError::Hid(HidError::Disconnected)) => {
                        invalidate_live_audio(&self.shared, "The base station disconnected");
                        return AfterEvent::StationLost;
                    }
                    Err(e) => {
                        log_warn!("Showing profile switch indicator failed: {e}");
                    }
                }
                AfterEvent::KeepWaiting
            }
            Err(e) => {
                log_warn!("Physical slot change confirmation failed: {e}");
                AfterEvent::NextPass
            }
        }
    }

    /// The wait timed out: clear an expired station cue, or run the next pass unless the headset
    /// is away.
    fn on_wait_timeout(&mut self, dev: &mut HidDevice, cfg: &Config) -> AfterEvent {
        if self.indicators.poll_expired(Instant::now()) {
            match sync_indicators(
                dev,
                &mut self.indicators,
                &cfg.lighting,
                &mut self.last_brightness,
                &self.shared,
            ) {
                Ok(()) => return AfterEvent::KeepWaiting,
                Err(EngineError::Hid(HidError::Disconnected)) => {
                    invalidate_live_audio(&self.shared, "The base station disconnected");
                    return AfterEvent::StationLost;
                }
                Err(e) => {
                    log_warn!("Restoring station lighting after cue failed: {e}");
                }
            }
        } else if self.indicators.next_deadline().is_some() || self.headset_away() {
            return AfterEvent::KeepWaiting;
        }
        AfterEvent::NextPass
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn while_the_headset_is_away_only_signs_of_use_start_a_pass() {
        let used = [
            Notification::BatteryChanged(BatteryInfo {
                charging: false,
                percent: 50,
            }),
            Notification::ChatMixChanged { level: 128 },
            Notification::PlaybackMuteChanged { unmuted: true },
            Notification::PlaybackLevelChanged { level: 10 },
            Notification::PlaybackEqChanged { eq_index: 1 },
            Notification::MicrophoneChanged,
        ];
        for n in used {
            assert_eq!(while_headset_away(&n), Some(AfterEvent::NextPass), "{n:?}");
        }
        // The station repeating that the link is down is no reason to ask it anything.
        assert_eq!(
            while_headset_away(&Notification::RfConnectionChanged { connected: false }),
            Some(AfterEvent::KeepWaiting)
        );
        // The link coming back and the station's own lights keep their usual handlers.
        for n in [
            Notification::RfConnectionChanged { connected: true },
            Notification::BrightnessChanged { percent: 50 },
            Notification::Other { sub_id: 0x13 },
        ] {
            assert_eq!(while_headset_away(&n), None, "{n:?}");
        }
    }
}

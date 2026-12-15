//! The background HID monitor, the only code that talks to the base station. Each pass reloads
//! the config, lets go of the station while the window restarts it or the PC resumes, opens it
//! when needed, runs one sync pass (`pass`) and then waits for headset notifications (`events`).

mod events;
mod pass;

use super::requests::{
    invalidate_live_audio, reject_pending_audio, reject_pending_battery_cue,
    reject_pending_button, reject_pending_profile,
};
use super::state::{apply_sync_outcome_to_state, update_all_state};
use super::{MonitorStatus, NOT_RESPONDING_AFTER, RESUME_SETTLE, SharedState, TrayColor};
use crate::config::{Config, StationLightingConfig};
use crate::engine::EngineError;
use crate::hid::{HidDevice, HidError};
use crate::indicators::IndicatorController;
use crate::ipc::ConnectionState;
use crate::profiles::ProfileSyncController;
use crate::protocol::{BatteryInfo, PromptSoundMode};
use crate::{log_error, log_info, log_warn};

use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

/// How a sync pass ends: with the sync outcome, or `None` when it served a request and had
/// nothing left to sync.
type PassResult = Result<Option<crate::profiles::ProfileSyncOutcome>, EngineError>;

/// What the monitor keeps from one pass to the next. The open base station handle is not part of
/// it: `Monitor::run` owns it, so a step can close it while it borrows the rest.
struct Monitor {
    shared: Arc<SharedState>,
    hwnd_usize: usize,
    wake_event: HANDLE,
    backup_dir: PathBuf,
    controller: ProfileSyncController,
    indicators: IndicatorController,
    last_battery: Option<BatteryInfo>,
    last_prompt: Option<PromptSoundMode>,
    last_brightness: Option<u8>,
    last_synced_config: Option<Config>,
    last_device_info: Option<crate::protocol::DeviceInfo>,
    station_buttons_loaded: bool,
    failures: u32,
    station_timeouts: u32,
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

pub(super) fn monitor_loop(shared: Arc<SharedState>, hwnd_usize: usize) {
    let wake_event = shared.wake_event as HANDLE;
    let backup_dir = Config::backup_dir();
    Monitor {
        shared,
        hwnd_usize,
        wake_event,
        backup_dir,
        controller: ProfileSyncController::new(),
        indicators: IndicatorController::new(),
        last_battery: None,
        last_prompt: None,
        last_brightness: None,
        last_synced_config: None,
        last_device_info: None,
        station_buttons_loaded: false,
        failures: 0,
        station_timeouts: 0,
    }
    .run();
}

impl Monitor {
    fn run(&mut self) {
        let mut device: Option<HidDevice> = None;

        while !self.shared.stop_flag.load(Ordering::Acquire) {
            let mut cfg = match Config::load_or_create() {
                Ok(c) => c,
                Err(e) => {
                    log_error!("Config load error: {e}");
                    Config::default()
                }
            };

            // Transfer any deferred per-slot writes queued while sleeping or via UpdateConfig.
            if let Ok(mut guard) = self.shared.deferred_slot_writes.lock() {
                for pending in guard.iter_mut() {
                    if let Some(write) = pending.take() {
                        self.controller.queue_slot_write(write);
                    }
                }
            }
            let explicit_select = self.shared.explicit_select_slot.lock().unwrap().take();

            let force = self.shared.force_reapply.swap(false, Ordering::AcqRel);
            if force {
                self.indicators.invalidate_hardware_cache();
            }
            self.indicators.on_config_updated(&cfg.lighting, Instant::now());

            if self.release_for_restart(&mut device, &cfg).is_break() {
                continue;
            }
            if self.wait_for_resume_settle(&mut device, &cfg).is_break() {
                continue;
            }
            if device.is_none() && self.open_station(&mut device, &cfg).is_break() {
                continue;
            }

            let dev = device.as_mut().unwrap();

            let mut station_responded = false;
            let result =
                self.sync_pass(dev, &mut cfg, force, explicit_select, &mut station_responded);

            let ControlFlow::Continue(wait_ms) =
                self.finish_pass(&mut device, &cfg, result, station_responded)
            else {
                continue;
            };

            // An EQ on/off change waits out its settle window; sync again when it ends.
            let hold_deadline = self.controller.write_hold_deadline();
            if hold_deadline.is_some()
                && let Ok(mut st) = self.shared.daemon_state.lock()
            {
                st.syncing = true;
            }

            self.wait_for_events(&mut device, &mut cfg, wait_ms, hold_deadline);
        }
        // Quitting must not drop an EQ change that is still waiting to be written.
        self.flush_before_quit(&mut device);
        reject_pending_audio(&self.shared, "The background service is stopping");
        reject_pending_profile(&self.shared, "The background service is stopping");
        reject_pending_battery_cue(&self.shared, "The background service is stopping");
        reject_pending_button(&self.shared, "The background service is stopping");
    }

    /// While the window restarts the base station, close its handle and wait.
    fn release_for_restart(
        &mut self,
        device: &mut Option<HidDevice>,
        cfg: &Config,
    ) -> ControlFlow<()> {
        let paused = {
            let mut until = self.shared.paused_until.lock().unwrap();
            if until.is_some_and(|t| Instant::now() >= t) {
                *until = None;
                *self.shared.resumed_at.lock().unwrap() = Some(Instant::now());
            }
            until.is_some()
        };
        if paused {
            invalidate_live_audio(&self.shared, "The base station is restarting");
            if device.take().is_some() {
                log_info!("Released the base station so it can be restarted");
            }
            self.controller.reset_connection(false);
            self.indicators.on_usb_disconnected();
            self.last_device_info = None;
            self.last_synced_config = None;
            self.station_buttons_loaded = false;
            self.failures = 0;
            self.station_timeouts = 0;
            let mut st = self.shared.daemon_state.lock().unwrap();
            st.last_message = "Base station restart in progress".to_owned();
            st.onboard_profiles = Some(self.controller.state_snapshot(cfg, false));
            st.station_buttons = None;
            drop(st);
            self.shared.released.store(true, Ordering::Release);
            unsafe { WaitForSingleObject(self.wake_event, 1_000) };
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }

    /// Right after the PC wakes, leave the base station alone until it has settled.
    fn wait_for_resume_settle(
        &mut self,
        device: &mut Option<HidDevice>,
        cfg: &Config,
    ) -> ControlFlow<()> {
        let settle_left = {
            let mut resumed = self.shared.resumed_at.lock().unwrap();
            let left = resumed.map_or(Duration::ZERO, |at| RESUME_SETTLE.saturating_sub(at.elapsed()));
            if left.is_zero() && resumed.take().is_some() {
                self.failures = 0;
                self.station_timeouts = 0;
            }
            left
        };
        if !settle_left.is_zero() {
            invalidate_live_audio(&self.shared, "Waiting for the base station");
            *device = None;
            self.controller.reset_connection(false);
            self.indicators.on_usb_disconnected();
            self.last_device_info = None;
            self.last_synced_config = None;
            self.station_buttons_loaded = false;
            let mut st = self.shared.daemon_state.lock().unwrap();
            st.last_message = "Waiting for the base station".to_owned();
            st.onboard_profiles = Some(self.controller.state_snapshot(cfg, false));
            st.station_buttons = None;
            drop(st);
            unsafe { WaitForSingleObject(self.wake_event, settle_left.as_millis() as u32) };
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }

    /// Open the base station. When that fails, report it and wait before the next try.
    fn open_station(&mut self, device: &mut Option<HidDevice>, cfg: &Config) -> ControlFlow<()> {
        match HidDevice::open_alpha2() {
            Ok(dev) => {
                invalidate_live_audio(&self.shared, "The base station reconnected");
                log_info!(
                    "Detected HyperX Cloud Alpha 2 Wireless base station: {}",
                    dev.path()
                );
                *device = Some(dev);
                self.controller.reset_connection(false);
                self.indicators.on_usb_disconnected();
                self.last_device_info = None;
                self.last_synced_config = None;
                self.station_buttons_loaded = false;
            }
            Err(HidError::NotFound) => {
                reject_pending_audio(&self.shared, "Headset base station not detected");
                reject_pending_profile(&self.shared, "Headset base station not detected");
                reject_pending_battery_cue(&self.shared, "Headset base station not detected");
                reject_pending_button(&self.shared, "Headset base station not detected");
                self.station_buttons_loaded = false;
                if let Ok(mut st) = self.shared.daemon_state.lock() {
                    st.station_buttons = None;
                }
                self.indicators.on_usb_disconnected();
                let profiles = self.controller.state_snapshot(cfg, false);
                update_all_state(
                    &self.shared,
                    self.hwnd_usize,
                    MonitorStatus {
                        color: TrayColor::Gray,
                        headline: "Headset base station not connected".to_string(),
                        tooltip: format!("HyperX EQ — Disconnected ({})", cfg.preset_name),
                    },
                    ConnectionState::Disconnected,
                    cfg,
                    None,
                    None,
                    None,
                    None,
                    Some(profiles),
                    "Headset base station not detected",
                );
                unsafe { WaitForSingleObject(self.wake_event, 5_000) };
                return ControlFlow::Break(());
            }
            Err(e) => {
                log_warn!("HID open failed: {e}");
                let msg = format!("HID error: {e}");
                reject_pending_audio(&self.shared, &msg);
                reject_pending_profile(&self.shared, &msg);
                reject_pending_battery_cue(&self.shared, &msg);
                reject_pending_button(&self.shared, &msg);
                self.station_buttons_loaded = false;
                if let Ok(mut st) = self.shared.daemon_state.lock() {
                    st.station_buttons = None;
                }
                self.indicators.on_usb_disconnected();
                let profiles = self.controller.state_snapshot(cfg, false);
                update_all_state(
                    &self.shared,
                    self.hwnd_usize,
                    MonitorStatus {
                        color: TrayColor::Red,
                        headline: msg.clone(),
                        tooltip: "HyperX EQ — HID open error (retrying)".to_string(),
                    },
                    ConnectionState::Error,
                    cfg,
                    None,
                    None,
                    None,
                    None,
                    Some(profiles),
                    &msg,
                );
                unsafe { WaitForSingleObject(self.wake_event, 3_000) };
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    /// Record how the pass ended. `Continue` carries how long to wait for headset notifications;
    /// `Break` starts the next pass, after the retry delay when the pass failed.
    fn finish_pass(
        &mut self,
        device: &mut Option<HidDevice>,
        cfg: &Config,
        result: PassResult,
        station_responded: bool,
    ) -> ControlFlow<(), u32> {
        let wait_ms = match result {
            Ok(None) => {
                self.failures = 0;
                60_000
            }
            Ok(Some(outcome)) => {
                if self.failures > 0 {
                    log_info!(
                        "Base station answered again after {} failed attempts",
                        self.failures
                    );
                }
                self.failures = 0;
                if outcome.config_changed
                    && let Err(e) = cfg.save()
                {
                    log_error!("Failed to save synced profile config: {e}");
                }
                let next_wait = apply_sync_outcome_to_state(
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
                if let Some(dev) = device.as_mut()
                    && let Err(EngineError::Hid(HidError::Disconnected)) = sync_indicators(
                        dev,
                        &mut self.indicators,
                        &cfg.lighting,
                        &mut self.last_brightness,
                        &self.shared,
                    )
                {
                    log_info!("Base station disconnected during indicator update");
                    invalidate_live_audio(&self.shared, "The base station disconnected");
                    *device = None;
                    self.controller.reset_connection(false);
                    self.indicators.on_usb_disconnected();
                    self.last_device_info = None;
                    self.last_battery = None;
                    self.last_synced_config = None;
                    self.station_buttons_loaded = false;
                    return ControlFlow::Break(());
                }
                next_wait
            }
            Err(EngineError::Hid(HidError::Disconnected)) => {
                log_info!("Base station disconnected");
                invalidate_live_audio(&self.shared, "The base station disconnected");
                *device = None;
                self.controller.reset_connection(false);
                self.indicators.on_usb_disconnected();
                self.last_device_info = None;
                self.last_battery = None;
                self.last_synced_config = None;
                self.station_buttons_loaded = false;
                if let Ok(mut st) = self.shared.daemon_state.lock() {
                    st.station_buttons = None;
                }
                return ControlFlow::Break(());
            }
            Err(e) => {
                self.retry_after_failure(device, cfg, e, station_responded);
                return ControlFlow::Break(());
            }
        };
        ControlFlow::Continue(wait_ms)
    }

    /// The pass failed: fail the waiting requests, report the error and wait before the retry.
    fn retry_after_failure(
        &mut self,
        device: &mut Option<HidDevice>,
        cfg: &Config,
        e: EngineError,
        station_responded: bool,
    ) {
        reject_pending_audio(&self.shared, &e.to_string());
        reject_pending_profile(&self.shared, &e.to_string());
        reject_pending_battery_cue(&self.shared, &e.to_string());
        reject_pending_button(&self.shared, &e.to_string());
        self.failures += 1;
        let delay = retry_delay(self.failures);
        // A query that gets no answer is not a lost device: reopening the handle and
        // resending the lights does not help, and hammering the station keeps it stuck.
        if matches!(e, EngineError::Hid(HidError::Io { .. })) {
            *device = None;
            self.controller.reset_connection(false);
            self.indicators.on_usb_disconnected();
            self.last_device_info = None;
            self.last_synced_config = None;
            self.station_buttons_loaded = false;
        }
        if self.failures <= 5 || self.failures.is_multiple_of(10) {
            log_warn!(
                "Headset sync failed ({e}); attempt {}, next try in {}s",
                self.failures,
                delay.as_secs()
            );
        }
        if !station_responded
            && matches!(&e, EngineError::Hid(hid_err) if hid_err.is_unanswered())
        {
            self.station_timeouts += 1;
        }
        let stuck = self.station_timeouts >= NOT_RESPONDING_AFTER;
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
        let profiles = self.controller.state_snapshot(cfg, false);
        update_all_state(
            &self.shared,
            self.hwnd_usize,
            MonitorStatus {
                color: TrayColor::Amber,
                headline: msg.clone(),
                tooltip,
            },
            conn,
            cfg,
            None,
            None,
            None,
            self.last_brightness,
            Some(profiles),
            &msg,
        );
        unsafe { WaitForSingleObject(self.wake_event, delay.as_millis() as u32) };
    }

    /// Write an EQ change that is still waiting before the monitor stops.
    fn flush_before_quit(&mut self, device: &mut Option<HidDevice>) {
        if let (Some(dev), Some(info)) = (device.as_mut(), self.last_device_info.as_ref()) {
            if let Ok(mut guard) = self.shared.deferred_slot_writes.lock() {
                for pending in guard.iter_mut() {
                    if let Some(write) = pending.take() {
                        self.controller.queue_slot_write(write);
                    }
                }
            }
            match Config::load_or_create() {
                Ok(mut cfg) => match self
                    .controller
                    .flush_pending(dev, &mut cfg, info, &self.backup_dir)
                {
                    Ok(Some(outcome)) => {
                        if outcome.config_changed
                            && let Err(e) = cfg.save()
                        {
                            log_error!("Failed to save config before quitting: {e}");
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        log_warn!("Could not write the waiting EQ change before quitting: {e}")
                    }
                },
                Err(e) => log_error!("Config load error: {e}"),
            }
        }
    }
}

/// Wait before the next attempt after `failures` failed ones in a row.
pub(super) fn retry_delay(failures: u32) -> Duration {
    const STEPS: [u64; 5] = [2, 5, 15, 30, 60];
    let i = (failures.max(1) as usize - 1).min(STEPS.len() - 1);
    Duration::from_secs(STEPS[i])
}

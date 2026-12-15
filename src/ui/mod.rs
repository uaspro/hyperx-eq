//! HyperX EQ Studio window (`eframe`/`egui`).
//!
//! Runs on demand as `hyperx-eq --ui` and talks over the local Named Pipe to the background tray
//! daemon (sole HID owner). Closing the window releases all GPU memory while the daemon keeps
//! monitoring at 0% CPU.
//!
//! Pages edit `state.config` directly. `update` compares the config before and after drawing, so
//! undo recording and syncing to the headset happen in one place for every control.

mod actions;
mod equalizer;
mod headset;
mod history;
mod microphone;
mod motion;
mod preset_files;
mod settings;
mod station;
#[cfg(test)]
mod tests;
mod theme;
mod widgets;

use crate::audio_routing::Routing;
use crate::buttons::{StationButtonTable, StationGesture};
use crate::config::{
    Config, RingLightMode, SavedPreset, StationLightingConfig, ngenuity_preferences_path,
};
use crate::engine::{AudioChange, MicrophoneChange};
use crate::ipc::{
    ConnectionState, DaemonState, IpcRequest, IpcResponse, SlotSyncStatus, send_request,
};
use crate::preset_io::ImportedPreset;
use crate::protocol::{
    CHAT_MIX_MAX, CHAT_MIX_MIN, GENERAL_KEY_RECORD_LEN, ONBOARD_EQ_SLOT_COUNT,
};
use crate::shortcuts::ShortcutAction;
use crate::startup::{is_startup_enabled, to_wide};
use history::{EditSource, History};
use actions::ActionGroup;
use station::{LocalPreview, StationTab, Zone};
use motion::{CurveMotion, Spring};
use theme::icon;
use widgets::Kind;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Key, KeyboardShortcut, Layout, Margin,
    Modifiers, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2,
};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The tray daemon finds the open window by this exact title.
const WINDOW_TITLE: &str = "HyperX EQ — Cloud Alpha 2 Wireless";

const SYNC_DEBOUNCE: f64 = 0.11;
/// Curve edits are flash writes: a drag is sent on release, scroll and arrow keys after a pause.
const CURVE_SETTLE: f64 = crate::profiles::WRITE_SETTLE.as_secs_f64();
/// How long a closing window waits for its last request to reach the background service.
const EXIT_SYNC_LIMIT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: f64 = 0.65;
const POLL_INTERVAL_SYNCING: f64 = 0.12;
/// The daemon may briefly report the previous config while it is still writing a new one.
const LOCAL_EDIT_GRACE: f64 = 2.0;
const CONFIRM_TIMEOUT: f64 = 6.0;
const SAVED_NOTICE: f64 = 2.0;
const OFFLINE_NOTICE_DELAY: f64 = 1.5;
const PAGE_TRANSITION: f64 = 0.24;
/// Windows sound routing is read again this long after the last answer, while the Headset page
/// shows it.
const ROUTING_CHECK_INTERVAL: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Equalizer,
    Headset,
    Station,
    Settings,
}

const PAGES: [Page; 4] = [Page::Equalizer, Page::Headset, Page::Station, Page::Settings];

enum WorkerCommand {
    PollState,
    ApplyConfig(Box<Config>),
    /// Apply the config and rewrite the active slot even if it already matches (`--force-apply`).
    ReapplyConfig(Box<Config>),
    SelectSlot(u8),
    WriteSlot {
        slot: u8,
        name: String,
        gains_db: [f32; 10],
        activate: bool,
        force: bool,
    },
    RestoreOnboardBackup,
    SetAudio(AudioChange),
    SetMicrophone {
        change: MicrophoneChange,
        session: u64,
    },
    SetStartup(bool),
    ImportNgenuity(String),
    PreviewCue(crate::indicators::CueEvent),
    WriteStationButtons(Vec<[u8; GENERAL_KEY_RECORD_LEN]>),
    RestoreStationKey {
        key: u8,
        factory: bool,
    },
    RestoreAllStationKeys {
        factory: bool,
    },
    RefreshStationButtons,
    RestartStation,
    StartDaemon,
    /// Open a web address with the default browser.
    OpenUrl(String),
    /// Ask for a preset or AutoEQ file and read it (answered by `WorkerEvent::PresetFile`).
    ImportPresetFile,
    /// Ask where to save this curve as a preset file and write it.
    ExportPresetFile { name: String, gains_db: [f32; 10] },
    /// Read Windows' default sound devices (answered by `WorkerEvent::AudioRouting`).
    CheckAudioRouting,
    /// List the apps with a window open, for per-game slots (answered by `WorkerEvent::WindowApps`).
    ListWindowApps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioField {
    Volume,
    Mute,
    ChatMix,
    Microphone,
}

impl AudioField {
    fn of(change: AudioChange) -> Self {
        match change {
            AudioChange::PlaybackVolume { .. } => Self::Volume,
            AudioChange::PlaybackMute { .. } => Self::Mute,
            AudioChange::ChatMix { .. } => Self::ChatMix,
            AudioChange::Microphone(_) => Self::Microphone,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Poll,
    Apply,
    Profile,
    Buttons,
    Audio(AudioField),
    Indicator,
    Import,
    Other,
}

enum WorkerEvent {
    State(Box<DaemonState>, Origin),
    Notice(String),
    /// The daemon answered but refused the request.
    Rejected(String, Origin),
    /// The daemon could not be reached.
    Unreachable(Origin),
    StationRestarted(Result<String, String>),
    /// A preset file dialog closed.
    PresetFile(preset_files::PresetFileOutcome),
    /// How Windows routes sound for the Game/Chat balance.
    AudioRouting(Routing),
    /// Executable names of the apps with a window open.
    WindowApps(Vec<String>),
}

/// The undoable part of the equalizer page, scoped to the slot being edited.
#[derive(Clone, PartialEq)]
struct EqSnapshot {
    slot: u8,
    preset_name: String,
    gains_db: [f32; 10],
    custom_presets: Vec<SavedPreset>,
}

impl EqSnapshot {
    fn of(cfg: &Config) -> Self {
        Self {
            slot: cfg.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8),
            preset_name: cfg.preset_name.clone(),
            gains_db: cfg.gains_db,
            custom_presets: cfg.custom_presets.clone(),
        }
    }

    fn restore(self, cfg: &mut Config) {
        cfg.custom_presets = self.custom_presets;
        cfg.set_slot_curve(self.slot, &self.preset_name, self.gains_db);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryStep {
    Undo,
    Redo,
}

struct Toast {
    text: String,
    error: bool,
    undo: bool,
    at: f64,
}

impl Toast {
    fn lifetime(&self) -> f64 {
        if self.undo || self.error { 6.0 } else { 2.6 }
    }
}

struct StudioApp {
    state: DaemonState,
    cmd_tx: Sender<WorkerCommand>,
    evt_rx: Receiver<WorkerEvent>,

    page: Page,
    page_dir: f32,
    page_at: f64,
    now: f64,
    reduced_motion: bool,

    curve: CurveMotion,
    volume: Spring,
    battery: Spring,
    mix: Spring,
    seen_preset: String,

    // Sync with the daemon
    dirty_since: Option<f64>,
    dirty_slot: Option<u8>,
    /// The waiting edit changes a slot curve, so it follows `CURVE_SETTLE`.
    dirty_curve: bool,
    /// The pending undo or redo came from the keyboard.
    step_from_keys: bool,
    pending_applies: usize,
    profile_in_flight: usize,
    buttons_in_flight: usize,
    last_slot_select: f64,
    /// An edit the daemon never received; it is sent again once the daemon is back.
    unsent: bool,
    confirm_since: Option<f64>,
    saved_at: Option<f64>,
    last_local_edit: f64,
    /// Gain, mute and chat mix live in the headset, not in config, so they sync via `SetAudio`.
    gain_dirty_since: Option<f64>,
    last_gain_edit: f64,
    gain_in_flight: usize,
    mix_dirty_since: Option<f64>,
    last_mix_edit: f64,
    mix_in_flight: usize,
    last_mute_edit: f64,
    mute_in_flight: usize,
    microphone_gain_edit: Option<(u8, f64)>,
    sidetone_edit: Option<(u8, f64)>,
    microphone_in_flight: Option<MicrophoneChange>,
    poll_in_flight: bool,
    last_poll: f64,
    service_down: bool,
    offline_since: Option<f64>,
    notice: (&'static str, &'static str),
    #[cfg(test)]
    now_unix_override: Option<u64>,

    // Editing
    eq_history: [History<EqSnapshot>; ONBOARD_EQ_SLOT_COUNT],
    light_history: History<StationLightingConfig>,
    pending_step: Option<HistoryStep>,
    edit_tag: Option<usize>,
    gesture: u64,
    grab_offset: f32,
    wheel_travel: f32,
    mix_grab_offset: f32,
    mix_wheel_travel: f32,
    volume_grab_offset: f32,
    volume_wheel_travel: f32,
    new_preset: Option<String>,
    focus_new_preset: bool,
    /// An import or export dialog is open.
    preset_dialog_open: bool,
    /// A preset read from a file, added in the next frame so it is undoable and synced.
    imported_preset: Option<ImportedPreset>,
    /// NGENUITY's `preferences.json`; tests point it at a fixture.
    ngenuity_path: PathBuf,
    /// NGENUITY presets, read when Settings opens.
    ngenuity: Option<settings::NgenuityPresets>,
    ngenuity_pick: Option<String>,
    restarting_station: bool,
    editing_slot_settings: bool,
    confirm_restore_backup: bool,
    button_draft: Option<StationButtonTable>,
    selected_gesture: StationGesture,
    confirm_restore_buttons: bool,
    last_button_notice: Option<&'static str>,
    zone: Zone,
    station_tab: StationTab,
    /// The Alerts tab shows its less common alerts.
    more_alerts: bool,
    action_group: ActionGroup,
    /// Key and gesture `action_group` was last picked for.
    action_group_for: Option<(u8, StationGesture)>,
    capturing_shortcut: Option<ShortcutAction>,
    preview_cue: Option<LocalPreview>,
    /// Windows sound routing as last read; `None` until the first answer.
    audio_routing: Option<Routing>,
    routing_in_flight: bool,
    last_routing_check: f64,
    /// Open apps for the Slot settings "Add app" list; `None` while they are being listed.
    window_apps: Option<Vec<String>>,

    toast: Option<Toast>,
}

pub fn run_ui_window() -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([920.0, 640.0])
            .with_icon(build_viewport_icon()),
        ..Default::default()
    };

    let (worker_done_tx, worker_done) = mpsc::channel::<()>();
    let result = eframe::run_native(
        "HyperX EQ",
        options,
        Box::new(move |cc| {
            tint_title_bar();
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let (evt_tx, evt_rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            let state = initial_state();
            thread::spawn(move || {
                ipc_worker(cmd_rx, evt_tx, ctx);
                drop(worker_done_tx);
            });
            Ok(Box::new(StudioApp::new(
                &cc.egui_ctx,
                state,
                cmd_tx,
                evt_rx,
                motion::reduced_motion(),
            )))
        }),
    )
    .map_err(|e| format!("UI failed to start: {e}"));
    // The window is gone, but an edit it flushed on close may still be on its way.
    let _ = worker_done.recv_timeout(EXIT_SYNC_LIMIT);
    result
}

fn initial_state() -> DaemonState {
    if let Ok(IpcResponse::State(s)) = send_request(&IpcRequest::GetState, 500) {
        return *s;
    }
    DaemonState {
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
        prompt_mode: None,
        led_brightness: None,
        startup_enabled: is_startup_enabled(),
        config: Config::load_or_create().unwrap_or_default(),
        syncing: false,
        last_message: String::new(),
        last_sync_unix_seconds: None,
        station_reads: 0,
        onboard_profiles: None,
        shortcuts: None,
        station_buttons: None,
    }
}

impl StudioApp {
    fn new(
        ctx: &egui::Context,
        state: DaemonState,
        cmd_tx: Sender<WorkerCommand>,
        evt_rx: Receiver<WorkerEvent>,
        reduced_motion: bool,
    ) -> Self {
        theme::apply(ctx, reduced_motion);
        Self {
            seen_preset: state.config.preset_name.clone(),
            state,
            cmd_tx,
            evt_rx,
            page: Page::Equalizer,
            page_dir: 0.0,
            page_at: f64::NEG_INFINITY,
            now: 0.0,
            reduced_motion,
            curve: CurveMotion::new(reduced_motion),
            volume: Spring::default(),
            battery: Spring::default(),
            mix: Spring::at(0.5),
            dirty_since: None,
            dirty_slot: None,
            dirty_curve: false,
            step_from_keys: false,
            pending_applies: 0,
            profile_in_flight: 0,
            buttons_in_flight: 0,
            last_slot_select: f64::NEG_INFINITY,
            unsent: false,
            confirm_since: None,
            saved_at: None,
            last_local_edit: f64::NEG_INFINITY,
            gain_dirty_since: None,
            last_gain_edit: f64::NEG_INFINITY,
            gain_in_flight: 0,
            mix_dirty_since: None,
            last_mix_edit: f64::NEG_INFINITY,
            mix_in_flight: 0,
            last_mute_edit: f64::NEG_INFINITY,
            mute_in_flight: 0,
            microphone_gain_edit: None,
            sidetone_edit: None,
            microphone_in_flight: None,
            poll_in_flight: false,
            last_poll: f64::NEG_INFINITY,
            service_down: false,
            offline_since: None,
            notice: ("", ""),
            #[cfg(test)]
            now_unix_override: None,
            eq_history: std::array::from_fn(|_| History::default()),
            light_history: History::default(),
            pending_step: None,
            edit_tag: None,
            gesture: 0,
            grab_offset: 0.0,
            wheel_travel: 0.0,
            mix_grab_offset: 0.0,
            mix_wheel_travel: 0.0,
            volume_grab_offset: 0.0,
            volume_wheel_travel: 0.0,
            new_preset: None,
            focus_new_preset: false,
            preset_dialog_open: false,
            imported_preset: None,
            // Tests never read the real NGENUITY files.
            ngenuity_path: if cfg!(test) {
                PathBuf::new()
            } else {
                ngenuity_preferences_path()
            },
            ngenuity: None,
            ngenuity_pick: None,
            restarting_station: false,
            editing_slot_settings: false,
            confirm_restore_backup: false,
            button_draft: None,
            selected_gesture: StationGesture::Tap,
            confirm_restore_buttons: false,
            last_button_notice: None,
            zone: Zone::Knob,
            station_tab: StationTab::Light,
            more_alerts: false,
            action_group: ActionGroup::Mic,
            action_group_for: None,
            capturing_shortcut: None,
            preview_cue: None,
            audio_routing: None,
            routing_in_flight: false,
            last_routing_check: f64::NEG_INFINITY,
            window_apps: None,
            toast: None,
        }
    }

    /// Animation clock for looping light effects; frozen when the user prefers reduced motion.
    fn clock(&self) -> f32 {
        if self.reduced_motion {
            0.0
        } else {
            (self.now % 3600.0) as f32
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.push_toast(text.into(), false, false);
    }

    fn toast_undo(&mut self, text: impl Into<String>) {
        self.push_toast(text.into(), false, true);
    }

    fn push_toast(&mut self, text: String, error: bool, undo: bool) {
        self.toast = Some(Toast {
            text,
            error,
            undo,
            at: self.now,
        });
    }

    fn send(&self, cmd: WorkerCommand) {
        // The worker only goes away together with the window.
        let _ = self.cmd_tx.send(cmd);
    }

    fn connected(&self) -> bool {
        !self.service_down && self.state.connection.audio_is_live()
    }

    pub(super) fn station_connected(&self) -> bool {
        !self.service_down
            && matches!(
                self.state.connection,
                ConnectionState::Active
                    | ConnectionState::Bypassed
                    | ConnectionState::HeadsetSleeping
            )
    }

    pub(super) fn confirmed_button_table(&self) -> Option<StationButtonTable> {
        self.state
            .station_buttons
            .as_ref()
            .filter(|b| b.supported && !b.records.is_empty())
            .map(|b| StationButtonTable::from_raw_records(b.records.clone()))
    }

    pub(super) fn effective_button_table(&self) -> Option<StationButtonTable> {
        self.button_draft
            .clone()
            .or_else(|| self.confirmed_button_table())
    }

    pub(super) fn has_button_draft_changes(&self) -> bool {
        match (&self.button_draft, self.confirmed_button_table()) {
            (Some(draft), Some(confirmed)) => *draft != confirmed,
            _ => false,
        }
    }

    pub(super) fn apply_button_draft(&mut self) {
        if !self.station_connected() || self.buttons_in_flight > 0 {
            return;
        }
        let Some(draft) = self.button_draft.clone() else {
            return;
        };
        if let Err(e) = draft.validate() {
            self.push_toast(e.to_string(), true, false);
            return;
        }
        self.confirm_restore_buttons = false;
        self.buttons_in_flight += 1;
        self.confirm_since = Some(self.now);
        self.last_button_notice = Some("Station keys saved to hardware");
        self.send(WorkerCommand::WriteStationButtons(draft.to_raw_records()));
    }

    pub(super) fn restore_station_key(&mut self, key: u8, factory: bool) {
        if !self.station_connected() || self.buttons_in_flight > 0 {
            return;
        }
        self.confirm_restore_buttons = false;
        self.buttons_in_flight += 1;
        self.confirm_since = Some(self.now);
        self.last_button_notice = Some(if factory {
            "Station key restored to factory default"
        } else {
            "Station key restored from original backup"
        });
        self.send(WorkerCommand::RestoreStationKey { key, factory });
    }

    pub(super) fn restore_all_station_keys(&mut self, factory: bool) {
        if !self.station_connected() || self.buttons_in_flight > 0 {
            return;
        }
        self.confirm_restore_buttons = false;
        self.buttons_in_flight += 1;
        self.confirm_since = Some(self.now);
        self.last_button_notice = Some(if factory {
            "All 6 station keys restored to factory defaults"
        } else {
            "All 6 station keys restored from original backup"
        });
        self.send(WorkerCommand::RestoreAllStationKeys { factory });
    }

    pub(super) fn refresh_station_buttons(&mut self) {
        if !self.station_connected() || self.buttons_in_flight > 0 {
            return;
        }
        self.buttons_in_flight += 1;
        self.last_button_notice = None;
        self.send(WorkerCommand::RefreshStationButtons);
    }

    fn has_synced(&self) -> bool {
        self.state.last_sync_unix_seconds.is_some()
    }

    fn now_unix(&self) -> u64 {
        #[cfg(test)]
        if let Some(t) = self.now_unix_override {
            return t;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    pub(super) fn freshness_label(&self) -> String {
        match self.state.last_sync_unix_seconds {
            Some(ts) => {
                let age = format_sync_age(ts, self.now_unix());
                if self.connected() {
                    format!("Live · synced {age}")
                } else {
                    format!("Cached · last synced {age}")
                }
            }
            None => {
                if self.connected() {
                    "Live".to_owned()
                } else {
                    "Not synced yet".to_owned()
                }
            }
        }
    }

    pub(super) fn set_chat_mix_immediate(&mut self, level: u8) {
        if !self.connected() || !(CHAT_MIX_MIN..=CHAT_MIX_MAX).contains(&level) {
            return;
        }
        if self.state.chat_mix_level == Some(level) && self.mix_dirty_since.is_none() {
            return;
        }
        self.state.chat_mix_level = Some(level);
        self.mix_dirty_since = None;
        self.last_mix_edit = self.now;
        self.mix_in_flight += 1;
        self.send(WorkerCommand::SetAudio(AudioChange::ChatMix { level }));
    }

    pub(super) fn set_playback_muted(&mut self, muted: bool) {
        if !self.connected() {
            return;
        }
        if self.state.playback_muted == Some(muted) && self.mute_in_flight == 0 {
            return;
        }
        self.state.playback_muted = Some(muted);
        self.last_mute_edit = self.now;
        self.mute_in_flight += 1;
        self.send(WorkerCommand::SetAudio(AudioChange::PlaybackMute { muted }));
    }

    fn clear_audio_field_guard(&mut self, field: AudioField) {
        match field {
            AudioField::Volume => {
                self.gain_dirty_since = None;
                self.last_gain_edit = f64::NEG_INFINITY;
            }
            AudioField::Mute => {
                self.last_mute_edit = f64::NEG_INFINITY;
            }
            AudioField::ChatMix => {
                self.mix_dirty_since = None;
                self.last_mix_edit = f64::NEG_INFINITY;
            }
            AudioField::Microphone => {
                self.cancel_microphone_edits();
                self.state.microphone = None;
            }
        }
    }

    fn cancel_pending_live_audio(&mut self) {
        self.gain_dirty_since = None;
        self.last_gain_edit = f64::NEG_INFINITY;
        self.mix_dirty_since = None;
        self.last_mix_edit = f64::NEG_INFINITY;
        self.last_mute_edit = f64::NEG_INFINITY;
        self.cancel_microphone_edits();
    }

    pub(super) fn active_eq_history(&self) -> &History<EqSnapshot> {
        let idx = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8) as usize - 1;
        &self.eq_history[idx]
    }

    fn active_eq_history_mut(&mut self) -> &mut History<EqSnapshot> {
        let idx = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8) as usize - 1;
        &mut self.eq_history[idx]
    }

    pub(super) fn slot_status(&self, slot: u8) -> SlotSyncStatus {
        let idx = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8) as usize - 1;
        let Some(profiles) = &self.state.onboard_profiles else {
            return SlotSyncStatus::Unknown;
        };
        let hw = &profiles.slots[idx];
        if matches!(hw.status, SlotSyncStatus::Invalid | SlotSyncStatus::Unsupported) {
            return hw.status;
        }
        if self.dirty_slot == Some(slot) && (self.dirty_since.is_some() || self.unsent) {
            return SlotSyncStatus::Pending;
        }
        hw.status
    }

    pub(super) fn can_edit_active_slot(&self) -> bool {
        let active = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        !matches!(
            self.slot_status(active),
            SlotSyncStatus::Invalid | SlotSyncStatus::Unsupported
        )
    }

    /// Select an onboard profile slot (`1..=3`). Distinct from writing: changes active index only.
    /// Any unsent debounced edit for the old slot is flushed strictly to that old slot first.
    pub(super) fn select_profile_slot(&mut self, target_slot: u8) {
        let target = target_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let current = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        if target == current {
            return;
        }
        if matches!(
            self.slot_status(target),
            SlotSyncStatus::Unsupported | SlotSyncStatus::Invalid
        ) {
            return;
        }

        // Flush any unsent debounced curve edit to its intended old slot (activate = false)
        // so it can never be applied to the newly selected slot.
        if self.dirty_since.is_some()
            && let Some(old_slot) = self.dirty_slot.take()
        {
            self.dirty_since = None;
            let gains = self
                .state
                .config
                .slot_desired_gains(old_slot)
                .unwrap_or(self.state.config.gains_db);
            let name = self.state.config.slot_name(old_slot);
            self.profile_in_flight += 1;
            self.send(WorkerCommand::WriteSlot {
                slot: old_slot,
                name,
                gains_db: gains,
                activate: false,
                force: false,
            });
        }

        let hw_gains = self
            .state
            .onboard_profiles
            .as_ref()
            .and_then(|p| p.slots[target as usize - 1].hardware_gains_db);
        self.state.config.select_active_slot(target, hw_gains);
        if !self.state.config.enabled {
            self.state.config.enabled = true;
        }
        self.confirm_restore_backup = false;
        self.curve.start_wave();

        if self.connected() {
            self.last_slot_select = self.now;
            self.profile_in_flight += 1;
            self.confirm_since = Some(self.now);
            self.send(WorkerCommand::SelectSlot(target));
        }
    }

    pub(super) fn restore_onboard_backup(&mut self) {
        if !self.connected() {
            return;
        }
        self.confirm_restore_backup = false;
        self.dirty_since = None;
        self.dirty_slot = None;
        self.profile_in_flight += 1;
        self.confirm_since = Some(self.now);
        self.send(WorkerCommand::RestoreOnboardBackup);
    }

    fn flush(&mut self) {
        self.dirty_since = None;
        self.dirty_slot = None;
        self.unsent = false;
        self.pending_applies += 1;
        self.confirm_since = Some(self.now);
        self.send(WorkerCommand::ApplyConfig(Box::new(self.state.config.clone())));
    }

    /// Settings > Troubleshooting: write the active slot to the headset again even if it already
    /// matches, like `--force-apply`. A waiting edit goes out with it.
    fn reapply_eq(&mut self) {
        self.dirty_since = None;
        self.dirty_slot = None;
        self.unsent = false;
        self.pending_applies += 1;
        self.confirm_since = Some(self.now);
        self.send(WorkerCommand::ReapplyConfig(Box::new(self.state.config.clone())));
        self.toast("Re-applying EQ to the headset");
    }

    /// Software replug of the base station; Windows asks for admin rights first.
    fn restart_station(&mut self) {
        if !self.restarting_station {
            self.restarting_station = true;
            self.send(WorkerCommand::RestartStation);
        }
    }

    fn import_from_ngenuity(&mut self, name: String) {
        if self.dirty_since.is_some() {
            self.flush();
        }
        self.send(WorkerCommand::ImportNgenuity(name));
    }

    fn handle_events(&mut self) {
        while let Ok(evt) = self.evt_rx.try_recv() {
            let origin = match &evt {
                WorkerEvent::State(_, o)
                | WorkerEvent::Rejected(_, o)
                | WorkerEvent::Unreachable(o) => Some(*o),
                WorkerEvent::Notice(_)
                | WorkerEvent::StationRestarted(_)
                | WorkerEvent::PresetFile(_)
                | WorkerEvent::AudioRouting(_)
                | WorkerEvent::WindowApps(_) => None,
            };
            match origin {
                Some(Origin::Apply) => {
                    self.pending_applies = self.pending_applies.saturating_sub(1);
                }
                Some(Origin::Profile) => {
                    self.profile_in_flight = self.profile_in_flight.saturating_sub(1);
                }
                Some(Origin::Buttons) => {
                    self.buttons_in_flight = self.buttons_in_flight.saturating_sub(1);
                }
                Some(Origin::Audio(AudioField::Volume)) => {
                    self.gain_in_flight = self.gain_in_flight.saturating_sub(1);
                }
                Some(Origin::Audio(AudioField::Mute)) => {
                    self.mute_in_flight = self.mute_in_flight.saturating_sub(1);
                }
                Some(Origin::Audio(AudioField::ChatMix)) => {
                    self.mix_in_flight = self.mix_in_flight.saturating_sub(1);
                }
                Some(Origin::Audio(AudioField::Microphone)) => self.microphone_in_flight = None,
                Some(Origin::Poll) => self.poll_in_flight = false,
                _ => {}
            }
            match evt {
                WorkerEvent::State(state, origin) => self.merge_state(*state, origin),
                WorkerEvent::Notice(text) => self.toast(text),
                WorkerEvent::StationRestarted(result) => {
                    self.restarting_station = false;
                    match result {
                        Ok(text) => self.toast(text),
                        Err(text) => self.push_toast(text, true, false),
                    }
                }
                WorkerEvent::PresetFile(outcome) => self.preset_file_closed(outcome),
                WorkerEvent::AudioRouting(routing) => {
                    self.routing_in_flight = false;
                    self.last_routing_check = self.now;
                    self.audio_routing = Some(routing);
                }
                WorkerEvent::WindowApps(apps) => self.window_apps = Some(apps),
                WorkerEvent::Rejected(text, origin) => {
                    self.confirm_since = None;
                    if let Origin::Audio(field) = origin {
                        self.clear_audio_field_guard(field);
                        if !self.poll_in_flight {
                            self.poll_in_flight = true;
                            self.last_poll = self.now;
                            self.send(WorkerCommand::PollState);
                        }
                    } else if origin == Origin::Profile {
                        self.last_slot_select = f64::NEG_INFINITY;
                        if !self.poll_in_flight {
                            self.poll_in_flight = true;
                            self.last_poll = self.now;
                            self.send(WorkerCommand::PollState);
                        }
                    } else if origin == Origin::Buttons {
                        self.last_button_notice = None;
                        if !self.poll_in_flight {
                            self.poll_in_flight = true;
                            self.last_poll = self.now;
                            self.send(WorkerCommand::PollState);
                        }
                    }
                    self.push_toast(text, true, false);
                }
                WorkerEvent::Unreachable(origin) => {
                    self.service_down = true;
                    self.confirm_since = None;
                    match origin {
                        Origin::Apply => self.unsent = true,
                        Origin::Profile => {
                            self.last_slot_select = f64::NEG_INFINITY;
                            self.push_toast(
                                "The background service is not responding".to_owned(),
                                true,
                                false,
                            );
                        }
                        Origin::Audio(field) => {
                            self.clear_audio_field_guard(field);
                            self.push_toast(
                                "The background service is not responding".to_owned(),
                                true,
                                false,
                            );
                        }
                        Origin::Buttons => {
                            self.last_button_notice = None;
                            self.push_toast(
                                "The background service is not responding".to_owned(),
                                true,
                                false,
                            );
                        }
                        Origin::Import | Origin::Indicator | Origin::Other => self.push_toast(
                            "The background service is not responding".to_owned(),
                            true,
                            false,
                        ),
                        Origin::Poll => {}
                    }
                }
            }
        }
    }

    fn merge_state(&mut self, mut new: DaemonState, origin: Origin) {
        self.service_down = false;
        let local_edit_pending = self.dirty_since.is_some()
            || self.pending_applies > 0
            || self.profile_in_flight > 0
            || self.unsent
            || self.now - self.last_local_edit < LOCAL_EDIT_GRACE
            || self.now - self.last_slot_select < LOCAL_EDIT_GRACE;
        let confirmed = !new.syncing && new.config == self.state.config;

        // Detect a confirmed physical wheel switch in Follow mode. Even if the user had an
        // unsaved debounced edit on the old slot, keep that edit strictly bound to the old slot
        // and display the newly selected slot's real curve without leaking across slots.
        let physical_slot_changed = origin == Origin::Poll
            && !self.state.config.lock_active_profile
            && self.profile_in_flight == 0
            && self.now - self.last_slot_select >= LOCAL_EDIT_GRACE
            && new
                .onboard_profiles
                .as_ref()
                .and_then(|p| p.confirmed_active_slot)
                .is_some_and(|hw_slot| {
                    hw_slot != self.state.config.onboard_slot && new.config.onboard_slot == hw_slot
                });

        if origin == Origin::Import {
            let before = EqSnapshot::of(&self.state.config);
            if before != EqSnapshot::of(&new.config) {
                self.record_eq(before);
            }
        } else if origin == Origin::Profile {
            // Authoritative profile op reply (SelectSlot / WriteSlot / RestoreBackup).
            if self.profile_in_flight == 0 {
                self.last_slot_select = f64::NEG_INFINITY;
            }
            if !new.syncing && self.confirm_since.take().is_some() && self.connected() {
                self.saved_at = Some(self.now);
                self.curve.start_pulse();
            }
        } else if physical_slot_changed {
            if self.dirty_since.is_some()
                && let Some(old_slot) = self.dirty_slot.take()
                && old_slot != new.config.onboard_slot
            {
                let old_gains = self
                    .state
                    .config
                    .slot_desired_gains(old_slot)
                    .unwrap_or(self.state.config.gains_db);
                let old_name = self.state.config.slot_name(old_slot);
                new.config.set_slot_curve(old_slot, &old_name, old_gains);
                self.dirty_since = None;
                self.unsent = false;
                self.profile_in_flight += 1;
                self.send(WorkerCommand::WriteSlot {
                    slot: old_slot,
                    name: old_name,
                    gains_db: old_gains,
                    activate: false,
                    force: false,
                });
            } else {
                self.dirty_since = None;
                self.dirty_slot = None;
            }
            self.last_local_edit = f64::NEG_INFINITY;
            self.curve.start_wave();
        } else if local_edit_pending {
            std::mem::swap(&mut new.config, &mut self.state.config);
        }
        if !new.connection.audio_is_live() {
            // Never replay pending live audio edits or mask stale state after sleep/disconnect.
            self.cancel_pending_live_audio();
        } else {
            if self.state.microphone.map(|mic| mic.session) != new.microphone.map(|mic| mic.session)
            {
                self.cancel_microphone_edits();
            }
            if let Origin::Audio(field) = origin {
                match field {
                    AudioField::Volume if self.gain_in_flight == 0 && self.gain_dirty_since.is_none() => {
                        self.last_gain_edit = f64::NEG_INFINITY;
                    }
                    AudioField::Mute if self.mute_in_flight == 0 => {
                        self.last_mute_edit = f64::NEG_INFINITY;
                    }
                    AudioField::ChatMix if self.mix_in_flight == 0 && self.mix_dirty_since.is_none() => {
                        self.last_mix_edit = f64::NEG_INFINITY;
                    }
                    _ => {}
                }
            }
            if new.playback_volume.is_some()
                && (self.gain_dirty_since.is_some()
                    || self.now - self.last_gain_edit < LOCAL_EDIT_GRACE)
            {
                new.playback_volume = self.state.playback_volume;
            }
            if new.chat_mix_level.is_some()
                && (self.mix_dirty_since.is_some()
                    || self.now - self.last_mix_edit < LOCAL_EDIT_GRACE)
            {
                new.chat_mix_level = self.state.chat_mix_level;
            }
            if new.playback_muted.is_some()
                && self.now - self.last_mute_edit < LOCAL_EDIT_GRACE
            {
                new.playback_muted = self.state.playback_muted;
            }
        }
        if new.serial != self.state.serial || new.station_buttons.is_none() {
            self.button_draft = None;
            self.confirm_restore_buttons = false;
        }
        if origin == Origin::Buttons {
            self.button_draft = None;
            self.confirm_restore_buttons = false;
            self.confirm_since = None;
            if let Some(msg) = self.last_button_notice.take() {
                self.toast(msg);
            }
        }
        self.state = new;

        if self.unsent {
            self.flush();
        } else if confirmed && self.pending_applies == 0 && self.confirm_since.take().is_some()
            && self.connected()
        {
            self.saved_at = Some(self.now);
            self.curve.start_pulse();
        }
    }

    fn record_eq(&mut self, before: EqSnapshot) {
        let source = self.edit_source(None);
        let idx = before.slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8) as usize - 1;
        self.eq_history[idx].record(before, source);
    }

    fn edit_source(&self, gesture: Option<u64>) -> EditSource {
        EditSource {
            gesture,
            band: self.edit_tag,
            at: self.now,
        }
    }

    /// Timers, polling and animation. Runs before drawing.
    fn tick(&mut self, ctx: &egui::Context) {
        let (now, dt, pressed, released) = ctx.input(|i| {
            (
                i.time,
                i.unstable_dt.min(0.05),
                i.pointer.any_pressed(),
                i.pointer.any_released(),
            )
        });
        self.now = now;
        if pressed {
            self.gesture += 1;
        }
        self.handle_events();

        // A held pointer is a drag in progress: a curve edit waits for its release.
        let held = ctx.input(|i| i.pointer.any_down());
        if self.dirty_since.is_some_and(|at| {
            if self.dirty_curve {
                released || (!held && now - at >= CURVE_SETTLE)
            } else {
                released || now - at >= SYNC_DEBOUNCE
            }
        }) {
            self.flush();
        }
        if !self.connected() {
            self.gain_dirty_since = None;
            self.mix_dirty_since = None;
        }
        if self
            .gain_dirty_since
            .is_some_and(|at| released || now - at >= SYNC_DEBOUNCE)
        {
            self.gain_dirty_since = None;
            if self.connected()
                && let Some(percent) = self.state.playback_volume
            {
                self.gain_in_flight += 1;
                self.send(WorkerCommand::SetAudio(AudioChange::PlaybackVolume {
                    percent,
                }));
            }
        }
        if self
            .mix_dirty_since
            .is_some_and(|at| released || now - at >= SYNC_DEBOUNCE)
        {
            self.mix_dirty_since = None;
            if self.connected()
                && let Some(level) = self.state.chat_mix_level
            {
                self.mix_in_flight += 1;
                self.send(WorkerCommand::SetAudio(AudioChange::ChatMix { level }));
            }
        }
        self.flush_microphone_edits(released);
        if self
            .confirm_since
            .is_some_and(|at| now - at > CONFIRM_TIMEOUT)
        {
            self.confirm_since = None;
        }
        let interval = if self.confirm_since.is_some() {
            POLL_INTERVAL_SYNCING
        } else {
            POLL_INTERVAL
        };
        if !self.poll_in_flight && now - self.last_poll >= interval {
            self.poll_in_flight = true;
            self.last_poll = now;
            self.send(WorkerCommand::PollState);
        }
        // Windows sound routing is read only while the Headset page is on screen.
        if self.page == Page::Headset
            && !self.routing_in_flight
            && now - self.last_routing_check >= ROUTING_CHECK_INTERVAL
            && ctx.input(|i| i.viewport().minimized != Some(true))
        {
            self.routing_in_flight = true;
            self.last_routing_check = now;
            self.send(WorkerCommand::CheckAudioRouting);
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|t| now - t.at > t.lifetime())
        {
            self.toast = None;
        }
        if self.connected() {
            self.offline_since = None;
        } else if self.offline_since.is_none() {
            self.offline_since = Some(now);
        }

        if self.seen_preset != self.state.config.preset_name {
            self.seen_preset = self.state.config.preset_name.clone();
            self.curve.start_wave();
        }
        let mut moving = self.curve.tick(
            &self.state.config.gains_db,
            self.state.config.enabled,
            now,
            dt,
        );
        let volume = self.state.playback_volume.unwrap_or(0).min(100) as f32;
        let battery = self.state.battery.map_or(0.0, |b| b.percent as f32);
        let mix = self
            .state
            .chat_mix_level
            .map_or(0.5, |m| (m.clamp(123, 133) - 123) as f32 / 10.0);
        if self.reduced_motion {
            self.volume = Spring::at(volume);
            self.battery = Spring::at(battery);
            self.mix = Spring::at(mix);
        } else {
            moving |= self.volume.step(volume, dt, 0.1);
            moving |= self.battery.step(battery, dt, 0.1);
            moving |= self.mix.step(mix, dt, 0.002);
            moving |= now - self.page_at < PAGE_TRANSITION;
        }

        let lights = &self.state.config.lighting;
        let preview_moving = self
            .preview_cue
            .as_ref()
            .is_some_and(|p| p.is_animated(lights, self.reduced_motion));
        // A preview ends by itself after 2 seconds, so keep drawing until it does.
        let preview_running = self.page == Page::Station && self.preview_cue.is_some();
        let effects_visible = self.page == Page::Station
            && (preview_running
                || (!self.reduced_motion
                    && (preview_moving
                        || (Self::lighting_is_moving(lights)
                            && self.station_tab == StationTab::Light
                            && (lights.ring_mode != RingLightMode::Solid
                                || self.zone == Zone::Knob)))
                    && ctx.input(|i| i.focused)));
        if moving {
            ctx.request_repaint();
        } else if effects_visible {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64(
                if self.dirty_since.is_some()
                    || self.gain_dirty_since.is_some()
                    || self.mix_dirty_since.is_some()
                    || self.microphone_gain_edit.is_some()
                    || self.sidetone_edit.is_some()
                    || self.confirm_since.is_some()
                {
                    0.06
                } else {
                    POLL_INTERVAL
                },
            ));
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.capturing_shortcut.is_some() {
            return;
        }
        let typing = ctx
            .memory(|m| m.focused())
            .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some());
        if typing {
            return;
        }
        let hit = |mods: Modifiers, key: Key| {
            ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(mods, key)))
        };
        if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || hit(Modifiers::COMMAND, Key::Y) {
            self.pending_step = Some(HistoryStep::Redo);
            self.step_from_keys = true;
        } else if hit(Modifiers::COMMAND, Key::Z) {
            self.pending_step = Some(HistoryStep::Undo);
            self.step_from_keys = true;
        }
        if hit(Modifiers::COMMAND, Key::S)
            && self.page == Page::Equalizer
            && self.state.config.is_current_preset_modified()
        {
            self.save_active_preset();
        }
    }

    /// Record undo steps for whatever this frame changed and schedule the sync.
    fn commit_changes(&mut self, ctx: &egui::Context, before: Config) {
        if self.state.config != before {
            let slot_switched_in_frame = self.state.config.onboard_slot != before.onboard_slot;
            if !slot_switched_in_frame
                && (self.state.config.gains_db != before.gains_db
                    || self.state.config.preset_name != before.preset_name)
            {
                self.state.config.sync_active_slot_from_top_level();
            }

            if !slot_switched_in_frame {
                let held = ctx.input(|i| i.pointer.any_down());
                let in_gesture = held || ctx.input(|i| i.pointer.any_released());
                let source = self.edit_source(in_gesture.then_some(self.gesture));
                let curve_edit = changes_slot_curve(&before, &self.state.config);
                let eq_before = EqSnapshot::of(&before);
                if eq_before != EqSnapshot::of(&self.state.config) {
                    let idx =
                        eq_before.slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8) as usize - 1;
                    self.eq_history[idx].record(eq_before, source);
                    self.expire_undo_toast();
                }
                if before.lighting != self.state.config.lighting {
                    self.light_history.record(before.lighting, source);
                    self.expire_undo_toast();
                }
                self.last_local_edit = self.now;
                if held || self.edit_tag.is_some() {
                    self.dirty_curve =
                        curve_edit || (self.dirty_since.is_some() && self.dirty_curve);
                    self.dirty_since = Some(self.now);
                    self.dirty_slot = Some(self.state.config.onboard_slot);
                } else {
                    self.flush();
                }
            }
        }
        self.edit_tag = None;

        if let Some(step) = self.pending_step.take() {
            self.apply_history(step);
        }
        let syncing = self.dirty_since.is_some()
            || self.gain_dirty_since.is_some()
            || self.mix_dirty_since.is_some();
        ctx.request_repaint_after(Duration::from_millis(if syncing {
            60
        } else {
            650
        }));
    }

    /// A toast's Undo button must only ever undo the edit it talks about.
    fn expire_undo_toast(&mut self) {
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.undo && t.at < self.now)
        {
            self.toast = None;
        }
    }

    fn apply_history(&mut self, step: HistoryStep) {
        let from_keys = std::mem::take(&mut self.step_from_keys);
        let gains_before = self.state.config.gains_db;
        let changed = match self.page {
            Page::Equalizer => {
                let current = EqSnapshot::of(&self.state.config);
                let target = match step {
                    HistoryStep::Undo => self.active_eq_history_mut().undo(current),
                    HistoryStep::Redo => self.active_eq_history_mut().redo(current),
                };
                target.map(|t| t.restore(&mut self.state.config)).is_some()
            }
            Page::Station => {
                let current = self.state.config.lighting.clone();
                let target = match step {
                    HistoryStep::Undo => self.light_history.undo(current),
                    HistoryStep::Redo => self.light_history.redo(current),
                };
                target.map(|t| self.state.config.lighting = t).is_some()
            }
            Page::Headset | Page::Settings => false,
        };
        if changed {
            if self.toast.as_ref().is_some_and(|t| t.undo) {
                self.toast = None;
            }
            self.last_local_edit = self.now;
            if from_keys && self.state.config.gains_db != gains_before {
                // Repeated Ctrl+Z is a keyboard curve edit: write once it settles.
                self.dirty_curve = true;
                self.dirty_since = Some(self.now);
                self.dirty_slot = Some(self.state.config.onboard_slot);
            } else {
                self.flush();
            }
        }
    }

    fn go_to(&mut self, page: Page) {
        if page != self.page {
            self.page_dir = if page as u8 > self.page as u8 {
                1.0
            } else {
                -1.0
            };
            self.page = page;
            self.page_at = self.now;
            if page != Page::Station {
                self.preview_cue = None;
                self.confirm_restore_buttons = false;
            }
            if page != Page::Settings {
                self.capturing_shortcut = None;
            } else {
                // Read NGENUITY's presets again, in case they changed while Settings was closed.
                self.ngenuity = None;
            }
            // Undo in a toast applies to the page it appeared on.
            if self.toast.as_ref().is_some_and(|t| t.undo) {
                self.toast = None;
            }
        }
    }
}

impl eframe::App for StudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
        let before = self.state.config.clone();
        self.handle_shortcuts(ctx);
        self.add_imported_preset();

        egui::TopBottomPanel::top("header")
            .exact_height(68.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(theme::BG)
                    .inner_margin(Margin::symmetric(18, 0)),
            )
            .show(ctx, |ui| self.draw_header(ui));

        let offline = self
            .offline_since
            .is_some_and(|at| self.now - at > OFFLINE_NOTICE_DELAY);
        egui::TopBottomPanel::top("notice")
            .show_separator_line(false)
            .frame(Frame::new().fill(theme::BG).inner_margin(Margin {
                left: 18,
                right: 18,
                top: 0,
                bottom: 12,
            }))
            .show_animated(ctx, offline, |ui| self.draw_notice(ui));

        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::BG).inner_margin(Margin {
                left: 18,
                right: 18,
                top: 0,
                bottom: 18,
            }))
            .show(ctx, |ui| {
                let t = if self.reduced_motion {
                    1.0
                } else {
                    ((self.now - self.page_at) / PAGE_TRANSITION).clamp(0.0, 1.0) as f32
                };
                let t = egui::emath::easing::cubic_out(t);
                ui.multiply_opacity(t);
                let shift = Vec2::new(self.page_dir * (1.0 - t) * 28.0, 0.0);
                let rect = ui.max_rect().translate(shift);
                match self.page {
                    Page::Equalizer => self.draw_equalizer(ui, rect),
                    Page::Headset => self.draw_headset(ui, rect),
                    Page::Station => self.draw_station_page(ui, rect),
                    Page::Settings => self.draw_settings(ui, rect),
                }
            });
        self.draw_toast(ctx);
        self.commit_changes(ctx, before);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // A curve edit still waiting for its pause goes out now, to the slot it was made on.
        if self.dirty_since.is_some() || self.unsent {
            self.flush();
        }
    }
}

impl StudioApp {
    fn draw_header(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        let logo = Rect::from_center_size(
            Pos2::new(full.left() + 20.0, full.center().y),
            Vec2::splat(40.0),
        );
        self.draw_logo(ui, logo);

        let (color, status) = self.status();
        let x = logo.right() + 12.0;
        ui.painter().text(
            Pos2::new(x, full.center().y - 9.0),
            Align2::LEFT_CENTER,
            "Cloud Alpha 2 Wireless",
            theme::strong(14.5),
            theme::TEXT,
        );
        let dot = Pos2::new(x + 4.0, full.center().y + 11.0);
        if self.connected() {
            widgets::glow(ui.painter(), dot, 8.0, theme::alpha(color, 0.5));
        }
        ui.painter().circle_filled(dot, 3.5, color);
        ui.painter().text(
            dot + Vec2::new(11.0, 0.0),
            Align2::LEFT_CENTER,
            status,
            theme::body(12.5),
            theme::TEXT_MUTED,
        );

        // Center the tabs on the window, but never under the device name or the telemetry.
        let device_right = x + ui
            .painter()
            .layout_no_wrap("Cloud Alpha 2 Wireless".to_owned(), theme::strong(14.5), theme::TEXT)
            .size()
            .x
            .max(
                15.0 + ui
                    .painter()
                    .layout_no_wrap(status.to_owned(), theme::body(12.5), theme::TEXT)
                    .size()
                    .x,
            );
        let lo = device_right + 20.0;
        let hi = full.right() - 190.0;
        let width = (hi - lo).clamp(380.0, 500.0);
        let cx = full.center().x.clamp(lo + width * 0.5, (hi - width * 0.5).max(lo + width * 0.5));
        let tabs = Rect::from_center_size(Pos2::new(cx, full.center().y), Vec2::new(width, 42.0));
        let items = [
            (icon::EQUALIZER, "Equalizer"),
            (icon::HEADSET, "Headset"),
            (icon::LIGHT, "Station"),
            (icon::SETTINGS, "Settings"),
        ];
        if let Some(i) = widgets::segmented(ui, tabs, "pages", &items, self.page as usize) {
            self.go_to(PAGES[i]);
        }

        let right = Rect::from_min_max(Pos2::new(tabs.right() + 12.0, full.top()), full.max);
        widgets::area(ui, right, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.draw_telemetry(ui);
                self.draw_sync_status(ui);
            });
        });
    }

    fn status(&self) -> (Color32, &'static str) {
        if self.service_down {
            return (theme::ACCENT, "Service not running");
        }
        match self.state.connection {
            ConnectionState::Active => (theme::GREEN, "Connected"),
            ConnectionState::Bypassed => (theme::GREEN, "Connected, EQ off"),
            ConnectionState::HeadsetSleeping => (theme::AMBER, "Headset is asleep"),
            ConnectionState::Reconnecting => (theme::AMBER, "Reconnecting"),
            ConnectionState::NotResponding => (theme::ACCENT, "Station not responding"),
            ConnectionState::Disconnected => (theme::TEXT_MUTED, "Station not found"),
            ConnectionState::Error => (theme::AMBER, "Reconnecting"),
        }
    }

    fn draw_telemetry(&self, ui: &mut Ui) {
        let live = self.connected();
        if !live && !self.has_synced() {
            return;
        }
        let stale_hint = (!live).then(|| self.freshness_label());
        if !live && self.has_synced() {
            ui.label(
                egui::RichText::new("Cached")
                    .font(theme::body(11.5))
                    .color(theme::AMBER),
            )
            .on_hover_text(self.freshness_label());
            ui.add_space(6.0);
        }
        if let Some(b) = self.state.battery {
            let color = if !live {
                theme::TEXT_MUTED
            } else if b.percent <= 15 && !b.charging {
                theme::ACCENT
            } else if b.charging {
                theme::GREEN
            } else {
                theme::TEXT_SOFT
            };
            ui.label(
                egui::RichText::new(format!("{}%", b.percent))
                    .font(theme::strong(13.0))
                    .color(if live { theme::TEXT } else { theme::TEXT_MUTED }),
            );
            let (r, resp) = ui.allocate_exact_size(Vec2::new(28.0, 14.0), Sense::hover());
            widgets::battery(ui.painter(), r, self.battery.value, color);
            let tip = if let Some(stale) = &stale_hint {
                format!("Headset battery ({stale})")
            } else if b.charging {
                "Headset battery, charging".to_owned()
            } else {
                "Headset battery".to_owned()
            };
            resp.on_hover_text(tip);
            ui.add_space(8.0);
        }
        if let Some(v) = self.state.playback_volume {
            let muted = self.state.playback_muted == Some(true);
            let text = if muted {
                "Muted".to_owned()
            } else {
                format!("{}%", v.min(100))
            };
            ui.label(
                egui::RichText::new(text)
                    .font(theme::strong(13.0))
                    .color(if !live {
                        theme::TEXT_MUTED
                    } else if muted {
                        theme::AMBER
                    } else {
                        theme::TEXT
                    }),
            );
            let tip = if let Some(stale) = &stale_hint {
                format!("Headset volume ({stale})")
            } else {
                "Headset volume, set on the Headset page or with the station knob".to_owned()
            };
            ui.label(
                egui::RichText::new(if muted { icon::MUTED } else { icon::VOLUME })
                    .font(theme::icons(15.0))
                    .color(if live {
                        theme::TEXT_SOFT
                    } else {
                        theme::TEXT_MUTED
                    }),
            )
            .on_hover_text(tip);
            ui.add_space(8.0);
        }
    }

    fn draw_sync_status(&self, ui: &mut Ui) {
        let saving =
            self.connected() && (self.dirty_since.is_some() || self.confirm_since.is_some());
        let since_saved = self.saved_at.map_or(f64::INFINITY, |at| self.now - at);
        if saving {
            ui.label(
                egui::RichText::new("Saving")
                    .font(theme::body(12.5))
                    .color(theme::TEXT_MUTED),
            );
        } else if since_saved < SAVED_NOTICE {
            let fade = ((SAVED_NOTICE - since_saved) / 0.4).min(1.0) as f32;
            ui.multiply_opacity(fade);
            ui.label(
                egui::RichText::new("Saved")
                    .font(theme::body(12.5))
                    .color(theme::GREEN),
            )
            .on_hover_text("Stored in the headset");
            ui.ctx().request_repaint_after(Duration::from_millis(60));
        }
    }

    fn draw_notice(&mut self, ui: &mut Ui) {
        if !self.connected() {
            self.notice = if self.service_down {
                (
                    "The background service is not running.",
                    "Your changes are sent as soon as it is back.",
                )
            } else {
                match self.state.connection {
                    ConnectionState::HeadsetSleeping => (
                        "The headset is asleep.",
                        "You can keep editing. Changes apply when it wakes up.",
                    ),
                    ConnectionState::Reconnecting => (
                        "Reconnecting to the base station.",
                        "Waiting for a fresh response from the headset.",
                    ),
                    ConnectionState::Error => {
                        if self.state.last_message.contains("no matching reply") {
                            (
                                "The base station sent no matching reply.",
                                "Try restarting the base station here or replugging USB.",
                            )
                        } else {
                            (
                                "Reconnecting to the headset.",
                                "Changes apply once the connection is back.",
                            )
                        }
                    }
                    ConnectionState::NotResponding => (
                        "The base station stopped responding.",
                        "Restart it here or unplug and replug USB.",
                    ),
                    _ => (
                        "Base station not found.",
                        "Plug it in over USB. Changes apply once it is connected.",
                    ),
                }
            };
        }
        let (title, detail) = self.notice;
        Frame::new()
            .fill(Color32::from_rgb(46, 36, 22))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(16, 6))
            .show(ui, |ui| {
                ui.set_min_height(34.0);
                ui.horizontal_centered(|ui| {
                    ui.label(
                        egui::RichText::new(icon::INFO)
                            .font(theme::icons(15.0))
                            .color(theme::AMBER),
                    );
                    ui.label(
                        egui::RichText::new(title)
                            .font(theme::strong(13.5))
                            .color(theme::TEXT),
                    );
                    ui.label(
                        egui::RichText::new(detail)
                            .font(theme::body(13.5))
                            .color(theme::TEXT_SOFT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.service_down
                            && widgets::button(ui, None, "Start service", Kind::Quiet).clicked()
                        {
                            self.send(WorkerCommand::StartDaemon);
                        }
                        if !self.service_down
                            && (self.state.connection == ConnectionState::NotResponding
                                || (self.state.connection == ConnectionState::Error
                                    && self.state.last_message.contains("no matching reply")))
                        {
                            self.restart_station_button(ui);
                        }
                    });
                });
            });
    }

    pub(super) fn restart_station_button(&mut self, ui: &mut Ui) {
        let label = if self.restarting_station {
            "Restarting…"
        } else {
            "Restart base station"
        };
        let found = self.state.connection != ConnectionState::Disconnected && !self.service_down;
        let tip = if self.restarting_station {
            "Waiting for the base station to restart and answer a fresh query."
        } else {
            "Same as unplugging it and plugging it back in. Windows asks for admin rights."
        };
        ui.add_enabled_ui(found && !self.restarting_station, |ui| {
            if widgets::button(ui, Some(icon::RESTORE), label, Kind::Quiet)
                .on_hover_text(tip)
                .clicked()
            {
                self.restart_station();
            }
        });
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else { return };
        let age = self.now - toast.at;
        let left = toast.lifetime() - age;
        let t = if self.reduced_motion {
            1.0
        } else {
            egui::emath::easing::cubic_out((age.min(left) / 0.22).clamp(0.0, 1.0) as f32)
        };
        // Sit over empty space: the station pages have controls along the bottom edge.
        let lift = if self.page == Page::Station {
            88.0
        } else {
            28.0
        };
        let mut undo = false;
        let mut close = false;
        egui::Area::new(egui::Id::new("toast"))
            .order(egui::Order::Foreground)
            .anchor(
                Align2::CENTER_BOTTOM,
                Vec2::new(0.0, (1.0 - t) * 24.0 - lift),
            )
            .show(ctx, |ui| {
                ui.multiply_opacity(t);
                Frame::new()
                    .fill(theme::HOVER)
                    .corner_radius(CornerRadius::same(14))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 28,
                        spread: 0,
                        color: Color32::from_black_alpha(150),
                    })
                    .inner_margin(Margin {
                        left: 18,
                        right: 8,
                        top: 7,
                        bottom: 7,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.set_min_height(34.0);
                            ui.label(
                                egui::RichText::new(widgets::status_icon(toast.error))
                                    .font(theme::icons(14.0))
                                    .color(if toast.error {
                                        theme::AMBER
                                    } else {
                                        theme::GREEN
                                    }),
                            );
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&toast.text)
                                        .font(theme::body(13.5))
                                        .color(theme::TEXT),
                                )
                                .wrap_mode(egui::TextWrapMode::Extend),
                            );
                            if toast.undo {
                                undo = widgets::button(ui, None, "Undo", Kind::Quiet).clicked();
                            }
                            close =
                                widgets::icon_button(ui, icon::CLOSE, "Dismiss", true).clicked();
                        });
                    });
            });
        if undo {
            self.pending_step = Some(HistoryStep::Undo);
        }
        if close {
            self.toast = None;
        }
        // Repaint through the entrance and exit only.
        let wait = if age < 0.25 || left < 0.25 {
            0.0
        } else {
            left - 0.25
        };
        ctx.request_repaint_after(Duration::from_secs_f64(wait.max(0.0)));
    }

    /// Headphones whose three bars follow the bass, mids and treble of the live curve.
    fn draw_logo(&self, ui: &Ui, rect: Rect) {
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(12), theme::CARD);
        let c = rect.center() + Vec2::new(0.0, 2.0);
        let r = 11.0;
        let band: Vec<Pos2> = (0..=16)
            .map(|i| {
                let a = std::f32::consts::PI * (1.0 + i as f32 / 16.0);
                c + Vec2::angled(a) * r
            })
            .collect();
        p.add(Shape::line(band, Stroke::new(2.2_f32, theme::TEXT)));
        for side in [-r, r] {
            p.rect_filled(
                Rect::from_center_size(c + Vec2::new(side, 4.0), Vec2::new(4.6, 9.0)),
                CornerRadius::same(2),
                theme::TEXT,
            );
        }
        let g = self.curve.gains();
        let en = self.curve.enabled.value;
        let avg = |from: usize, to: usize| {
            g[from..to].iter().sum::<f32>() / (to - from) as f32 / 8.0 * en
        };
        let color = theme::mix(theme::TEXT_MUTED, theme::ACCENT, en);
        for (dx, level) in [(-4.2, avg(0, 3)), (0.0, avg(3, 7)), (4.2, avg(7, 10))] {
            let h = (6.5 + level * 5.0).clamp(2.0, 11.0);
            p.rect_filled(
                Rect::from_min_max(
                    c + Vec2::new(dx - 1.1, 8.0 - h),
                    c + Vec2::new(dx + 1.1, 8.0),
                ),
                CornerRadius::same(1),
                color,
            );
        }
    }
}

/// The request for Apply or Re-apply of `config`. Re-apply (`force`, like `--force-apply`) writes
/// the active slot again even if it already matches.
fn config_request(cmd: WorkerCommand) -> Option<IpcRequest> {
    let (config, force) = match cmd {
        WorkerCommand::ApplyConfig(config) => (config, false),
        WorkerCommand::ReapplyConfig(config) => (config, true),
        _ => return None,
    };
    Some(IpcRequest::UpdateConfig { config, force })
}

fn ipc_worker(rx: Receiver<WorkerCommand>, tx: Sender<WorkerEvent>, ctx: egui::Context) {
    while let Ok(cmd) = rx.recv() {
        let (req, origin) = match cmd {
            WorkerCommand::PollState => (IpcRequest::GetState, Origin::Poll),
            cmd @ (WorkerCommand::ApplyConfig(_) | WorkerCommand::ReapplyConfig(_)) => {
                let Some(req) = config_request(cmd) else {
                    continue;
                };
                (req, Origin::Apply)
            }
            WorkerCommand::SelectSlot(slot) => (IpcRequest::SelectSlot { slot }, Origin::Profile),
            WorkerCommand::WriteSlot {
                slot,
                name,
                gains_db,
                activate,
                force,
            } => (
                IpcRequest::WriteSlot {
                    slot,
                    name,
                    gains_db,
                    activate,
                    force,
                },
                Origin::Profile,
            ),
            WorkerCommand::RestoreOnboardBackup => {
                (IpcRequest::RestoreOnboardBackup, Origin::Profile)
            }
            WorkerCommand::SetAudio(change) => (
                IpcRequest::SetAudio {
                    change,
                    microphone_session: None,
                },
                Origin::Audio(AudioField::of(change)),
            ),
            WorkerCommand::SetMicrophone { change, session } => (
                IpcRequest::SetAudio {
                    change: AudioChange::Microphone(change),
                    microphone_session: Some(session),
                },
                Origin::Audio(AudioField::Microphone),
            ),
            WorkerCommand::SetStartup(enabled) => {
                (IpcRequest::SetStartup { enabled }, Origin::Other)
            }
            WorkerCommand::ImportNgenuity(preset_name) => {
                (IpcRequest::ImportNgenuity { preset_name }, Origin::Import)
            }
            WorkerCommand::PreviewCue(cue) => (IpcRequest::PreviewCue { cue }, Origin::Indicator),
            WorkerCommand::WriteStationButtons(records) => {
                (IpcRequest::WriteStationButtons { records }, Origin::Buttons)
            }
            WorkerCommand::RestoreStationKey { key, factory } => (
                IpcRequest::RestoreStationKey { key, factory },
                Origin::Buttons,
            ),
            WorkerCommand::RestoreAllStationKeys { factory } => {
                (IpcRequest::RestoreAllStationKeys { factory }, Origin::Buttons)
            }
            WorkerCommand::RefreshStationButtons => {
                (IpcRequest::RefreshStationButtons, Origin::Buttons)
            }
            WorkerCommand::RestartStation => {
                let deadline = std::time::Instant::now() + crate::station::RECOVERY_WAIT_LIMIT;
                let outcome = crate::station::run_recovery(
                    |paused| match send_request(&IpcRequest::PauseStation { paused }, 6000) {
                        Ok(IpcResponse::State(st)) => Ok(*st),
                        Ok(IpcResponse::Error(e)) => Err(e),
                        Ok(IpcResponse::Ok(m)) => Err(m),
                        Err(e) => Err(e),
                    },
                    crate::station::restart_elevated,
                    || match send_request(&IpcRequest::GetState, 2000) {
                        Ok(IpcResponse::State(st)) => Ok(*st),
                        Ok(IpcResponse::Error(e)) => Err(e),
                        Ok(IpcResponse::Ok(m)) => Err(m),
                        Err(e) => Err(e),
                    },
                    |step| crate::station::wait_with_deadline(deadline, step),
                    crate::station::RECOVERY_WAIT_LIMIT,
                    crate::station::RECOVERY_POLL_STEP,
                );
                if let Ok(IpcResponse::State(st)) = send_request(&IpcRequest::GetState, 1500) {
                    let _ = tx.send(WorkerEvent::State(st, Origin::Poll));
                }
                let result = outcome.map(|o| o.message().to_owned());
                let _ = tx.send(WorkerEvent::StationRestarted(result));
                ctx.request_repaint();
                continue;
            }
            WorkerCommand::StartDaemon => {
                if let Ok(exe) = std::env::current_exe()
                    && let Err(e) = std::process::Command::new(exe).arg("--background").spawn()
                {
                    let text = format!("Could not start the service: {e}");
                    let _ = tx.send(WorkerEvent::Rejected(text, Origin::Other));
                    ctx.request_repaint();
                }
                continue;
            }
            WorkerCommand::OpenUrl(url) => {
                if !open_url(&url) {
                    let text = format!("Could not open {url}");
                    let _ = tx.send(WorkerEvent::Rejected(text, Origin::Other));
                    ctx.request_repaint();
                }
                continue;
            }
            WorkerCommand::ImportPresetFile => {
                preset_files::spawn(tx.clone(), ctx.clone(), preset_files::import);
                continue;
            }
            WorkerCommand::ExportPresetFile { name, gains_db } => {
                preset_files::spawn(tx.clone(), ctx.clone(), move || {
                    preset_files::export(&name, &gains_db)
                });
                continue;
            }
            WorkerCommand::CheckAudioRouting => {
                // On its own thread, so a slow Windows audio service never holds up requests to
                // the background service.
                let (tx, ctx) = (tx.clone(), ctx.clone());
                thread::spawn(move || {
                    let _ = tx.send(WorkerEvent::AudioRouting(crate::audio_routing::check()));
                    ctx.request_repaint();
                });
                continue;
            }
            WorkerCommand::ListWindowApps => {
                // Like the routing read: never queued behind a slow request to the service.
                let (tx, ctx) = (tx.clone(), ctx.clone());
                thread::spawn(move || {
                    let _ = tx.send(WorkerEvent::WindowApps(crate::autoswitch::window_apps()));
                    ctx.request_repaint();
                });
                continue;
            }
        };
        let timeout_ms = if matches!(origin, Origin::Buttons | Origin::Profile) {
            6000
        } else {
            2000
        };
        let evt = match send_request(&req, timeout_ms) {
            Ok(IpcResponse::State(s)) => WorkerEvent::State(s, origin),
            Ok(IpcResponse::Ok(text)) => {
                let _ = tx.send(WorkerEvent::Notice(text));
                match send_request(&IpcRequest::GetState, 1000) {
                    Ok(IpcResponse::State(s)) => WorkerEvent::State(s, origin),
                    // The request itself succeeded; the next poll reports a lost daemon.
                    _ => continue,
                }
            }
            Ok(IpcResponse::Error(text)) => {
                let msg = if matches!(origin, Origin::Audio(_))
                    && (text.contains("Invalid IPC request") || text.contains("unknown variant"))
                {
                    "Restart the background service to use this audio control".to_owned()
                } else if origin == Origin::Profile
                    && (text.contains("Invalid IPC request") || text.contains("unknown variant"))
                {
                    "Restart the background service to manage all three onboard profiles".to_owned()
                } else if origin == Origin::Indicator
                    && (text.contains("Invalid IPC request") || text.contains("unknown variant"))
                {
                    "Restart the background service to use station indicators".to_owned()
                } else if origin == Origin::Buttons
                    && (text.contains("Invalid IPC request") || text.contains("unknown variant"))
                {
                    "Restart the background service to remap station keys".to_owned()
                } else {
                    text
                };
                WorkerEvent::Rejected(msg, origin)
            }
            Err(_) => WorkerEvent::Unreachable(origin),
        };
        // Once the window has closed nobody reads replies, but queued requests still go out;
        // the loop ends when the window's sender is gone and the queue is empty.
        let _ = tx.send(evt);
        ctx.request_repaint();
    }
}

/// True when an edit changes a curve the daemon writes to an onboard slot (a flash write).
fn changes_slot_curve(before: &Config, after: &Config) -> bool {
    after.gains_db != before.gains_db
        || (1..=ONBOARD_EQ_SLOT_COUNT as u8)
            .any(|slot| after.slot_desired_gains(slot) != before.slot_desired_gains(slot))
}

/// Format elapsed time since the last verified sync as a concise human-readable age.
pub(super) fn format_sync_age(last_sync_unix: u64, now_unix: u64) -> String {
    let delta = now_unix.saturating_sub(last_sync_unix);
    if delta < 5 {
        "just now".to_owned()
    } else if delta < 60 {
        format!("{delta}s ago")
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

/// Blend the native title bar into the window background. Windows 10 ignores the color attribute
/// and keeps its dark title bar.
fn tint_title_bar() {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

    let title = to_wide(WINDOW_TITLE);
    let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if hwnd.is_null() {
        return;
    }
    let bg = theme::BG;
    let color = u32::from_le_bytes([bg.r(), bg.g(), bg.b(), 0]);
    for (attr, value) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
        (DWMWA_CAPTION_COLOR, color),
    ] {
        unsafe { DwmSetWindowAttribute(hwnd, attr as u32, (&raw const value).cast(), 4) };
    }
}

/// Hand `url` to the default browser. Returns false when Windows could not open it.
fn open_url(url: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let op = to_wide("open");
    let target = to_wide(url);
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW reports success with a value greater than 32.
    result as isize > 32
}

fn build_viewport_icon() -> egui::IconData {
    const SIZE: usize = 64;
    let rgba = (0..SIZE * SIZE)
        .flat_map(|i| {
            let u = ((i % SIZE) as f32 + 0.5) / SIZE as f32;
            let v = ((i / SIZE) as f32 + 0.5) / SIZE as f32;
            let (r, g, b, a) = crate::tray::sample_app_icon_rgba(u, v);
            [r, g, b, a].map(|c| (c * 255.0).round() as u8)
        })
        .collect();
    egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}

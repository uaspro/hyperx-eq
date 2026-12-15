//! Drives the real window contents headlessly, with the daemon replaced by plain channels.

use super::*;
use crate::buttons::{
    ButtonBackupInfo, FACTORY_STATION_RECORDS, HidKeyboardKey, MediaDacAction, StationAction,
    StationButtonTable, StationGesture,
};
use crate::config::{BUILTIN_PRESETS, DEFAULT_PRESET_NAME};
use crate::ipc::{
    ActiveProfileCue, BatteryInfoDto, HardwareSlotState, MicrophoneState, OnboardBackupInfo,
    OnboardProfilesState, SlotSyncStatus, StationButtonsState,
};
use crate::protocol::{MicrophoneSettings, PromptSoundMode};
use crate::shortcuts::ShortcutsRuntimeState;
use eframe::egui::accesskit::{Role, Toggled};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

struct Rig {
    harness: Harness<'static, StudioApp>,
    cmds: Receiver<WorkerCommand>,
    events: Sender<WorkerEvent>,
}

fn builtin_gains(name: &str) -> [f32; 10] {
    BUILTIN_PRESETS
        .iter()
        .find(|p| p.name == name)
        .map(|p| p.gains_db)
        .unwrap()
}

fn daemon_state() -> DaemonState {
    let mut config = Config::default();
    let slot2_gains = builtin_gains("FPS Footsteps");
    let slot3_gains = builtin_gains("Warm Immersion");
    config.set_slot_curve(1, DEFAULT_PRESET_NAME, config.gains_db);
    config.set_slot_curve(2, "FPS Footsteps", slot2_gains);
    config.set_slot_curve(3, "Warm Immersion", slot3_gains);
    config.custom_presets.push(SavedPreset {
        name: "Late night".to_owned(),
        gains_db: [-4.0, -3.0, -1.0, 0.0, 1.0, 2.0, 2.0, 1.0, 0.0, -2.0],
    });
    let slot1_color = config.slot_color(1);
    DaemonState {
        connection: ConnectionState::Active,
        serial: Some("TEST0001".to_owned()),
        mcu_fw: Some(24870),
        headset_fw: Some(0x6126),
        battery: Some(BatteryInfoDto {
            charging: false,
            percent: 64,
        }),
        battery_minutes_left: None,
        playback_volume: Some(80),
        playback_muted: Some(false),
        chat_mix_level: Some(128),
        microphone: Some(MicrophoneState {
            session: 101,
            muted: true,
            settings: MicrophoneSettings {
                gain: 10,
                monitoring: true,
                sidetone: 8,
            },
        }),
        prompt_mode: Some(PromptSoundMode::Tone),
        led_brightness: Some(50),
        startup_enabled: true,
        config,
        syncing: false,
        last_message: String::new(),
        last_sync_unix_seconds: Some(1_700_000_000),
        station_reads: 1,
        onboard_profiles: Some(OnboardProfilesState {
            supported_slots: 3,
            confirmed_active_slot: Some(1),
            active_cue: Some(ActiveProfileCue {
                slot: 1,
                color: slot1_color,
                change_seq: 1,
            }),
            slots: [
                HardwareSlotState {
                    index: 1,
                    status: SlotSyncStatus::Synced,
                    hardware_gains_db: Some([0.0; 10]),
                    error: None,
                },
                HardwareSlotState {
                    index: 2,
                    status: SlotSyncStatus::Synced,
                    hardware_gains_db: Some(slot2_gains),
                    error: None,
                },
                HardwareSlotState {
                    index: 3,
                    status: SlotSyncStatus::Synced,
                    hardware_gains_db: Some(slot3_gains),
                    error: None,
                },
            ],
            ready_to_write: true,
            backup: Some(OnboardBackupInfo {
                device_tag: "abcdef012345".to_owned(),
                captured_unix_seconds: 1_700_000_000,
                active_slot: 1,
                slot_count: 3,
            }),
            write_block_reason: None,
        }),
        shortcuts: Some(ShortcutsRuntimeState::default()),
        station_buttons: Some(StationButtonsState {
            supported: true,
            records: FACTORY_STATION_RECORDS.to_vec(),
            backup: Some(ButtonBackupInfo {
                device_tag: "abcdef012345".to_owned(),
                captured_unix_seconds: 1_700_000_000,
                record_count: 18,
            }),
            error: None,
        }),
    }
}

impl Rig {
    fn new(size: [f32; 2], state: DaemonState) -> Self {
        let (cmd_tx, cmds) = mpsc::channel();
        let (events, evt_rx) = mpsc::channel();
        let harness = Harness::builder()
            .with_size(Vec2::from(size))
            .with_step_dt(1.0 / 30.0)
            .build_eframe(move |cc| StudioApp::new(&cc.egui_ctx, state, cmd_tx, evt_rx, false));
        let mut rig = Self {
            harness,
            cmds,
            events,
        };
        rig.frames(45);
        rig.applied();
        rig
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.harness.step();
        }
    }

    fn click(&mut self, label: &str) {
        self.harness.get_by_label(label).click();
        self.frames(3);
    }

    fn config(&self) -> &Config {
        &self.harness.state().state.config
    }

    /// Configs sent to the daemon since the last call.
    fn applied(&self) -> Vec<Config> {
        self.cmds
            .try_iter()
            .filter_map(|c| match c {
                WorkerCommand::ApplyConfig(c) => Some(*c),
                _ => None,
            })
            .collect()
    }

    /// Gain levels sent to the daemon since the last call.
    fn gains_sent(&self) -> Vec<u8> {
        self.cmds
            .try_iter()
            .filter_map(|c| match c {
                WorkerCommand::SetAudio(AudioChange::PlaybackVolume { percent }) => Some(percent),
                _ => None,
            })
            .collect()
    }

    /// Live audio commands sent to the daemon since the last call.
    fn audio_sent(&self) -> Vec<AudioChange> {
        self.cmds
            .try_iter()
            .filter_map(|c| match c {
                WorkerCommand::SetAudio(change) => Some(change),
                _ => None,
            })
            .collect()
    }

    fn microphone_sent(&self) -> Vec<(MicrophoneChange, u64)> {
        self.cmds
            .try_iter()
            .filter_map(|c| match c {
                WorkerCommand::SetMicrophone { change, session } => Some((change, session)),
                _ => None,
            })
            .collect()
    }

    fn profile_cmds(&self) -> Vec<WorkerCommand> {
        self.cmds
            .try_iter()
            .filter(|c| {
                matches!(
                    c,
                    WorkerCommand::SelectSlot(_)
                        | WorkerCommand::WriteSlot { .. }
                        | WorkerCommand::RestoreOnboardBackup
                )
            })
            .collect()
    }

    fn reply(&mut self, state: DaemonState, origin: Origin) {
        self.events
            .send(WorkerEvent::State(Box::new(state), origin))
            .unwrap();
        self.frames(1);
    }
}

fn to_rect(bounds: Option<egui::accesskit::Rect>) -> Rect {
    let b = bounds.expect("widget has bounds");
    Rect::from_min_max(
        Pos2::new(b.x0 as f32, b.y0 as f32),
        Pos2::new(b.x1 as f32, b.y1 as f32),
    )
}

const DEFAULT_SIZE: [f32; 2] = [1080.0, 720.0];

/// Switch labels of every station alert on the Station > Alerts tab: the first four are always
/// shown, the rest sit under "More alerts".
const INDICATOR_CUES: [&str; 8] = [
    "Volume changes",
    "Mic is muted",
    "Battery is low",
    "Headset disconnects",
    "Sidetone is on",
    "Game/Chat mix changes",
    "EQ slot changes",
    "Charging finishes",
];

fn in_indicator_list(name: &str) -> bool {
    INDICATOR_CUES.contains(&name)
        || name.starts_with("Preview ")
        || name.starts_with("Mic mute indicator")
        || name.starts_with("Sidetone indicator")
        || name == "Keep them lit"
}
const MIN_SIZE: [f32; 2] = [920.0, 640.0];

#[test]
fn choosing_a_preset_sends_it_once() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("FPS Footsteps");
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].preset_name, "FPS Footsteps");
    let expected = BUILTIN_PRESETS
        .iter()
        .find(|p| p.name == "FPS Footsteps")
        .unwrap();
    assert_eq!(sent[0].gains_db, expected.gains_db);
}

#[test]
fn dragging_a_band_is_one_undo_step() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    let original = rig.config().gains_db;
    let band = to_rect(rig.harness.get_by_label("1k Hz").raw_bounds());
    let x = band.center().x;
    let input = |rig: &mut Rig, e: egui::Event| {
        rig.harness.input_mut().events.push(e);
        rig.frames(1);
    };
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let from = Pos2::new(x, band.top() + 60.0);
    let to = Pos2::new(x, band.top() + 180.0);
    input(&mut rig, egui::Event::PointerMoved(from));
    input(&mut rig, button(from, true));
    let high = rig.config().gains_db[5];
    for i in 1..=10 {
        let p = from + (to - from) * i as f32 / 10.0;
        input(&mut rig, egui::Event::PointerMoved(p));
        // Holding still mid-drag must not split the undo step.
        rig.frames(8);
    }
    input(&mut rig, button(to, false));
    rig.frames(2);
    let low = rig.config().gains_db[5];
    assert!(
        high > low + 2.0,
        "pointer down should lower the band: {high} -> {low}"
    );
    assert_eq!(rig.applied().last().unwrap().gains_db[5], low);

    rig.click("Undo (Ctrl+Z)");
    assert_eq!(rig.config().gains_db, original);
    assert_eq!(rig.applied().last().unwrap().gains_db, original);
    rig.click("Redo (Ctrl+Y)");
    assert_eq!(rig.config().gains_db[5], low);
}

#[test]
fn wheel_steps_half_a_decibel_and_shift_a_tenth() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Reset to flat");
    let pos = to_rect(rig.harness.get_by_label("250 Hz").raw_bounds()).center();
    let notch = |rig: &mut Rig, modifiers: Modifiers| {
        let input = rig.harness.input_mut();
        input.modifiers = modifiers;
        input.events.push(egui::Event::PointerMoved(pos));
        input.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            modifiers,
        });
        rig.frames(1);
        rig.harness.input_mut().modifiers = Modifiers::NONE;
        rig.frames(1);
    };
    // The first event only tells egui where the pointer is.
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    rig.frames(2);
    notch(&mut rig, Modifiers::NONE);
    assert_eq!(rig.config().gains_db[3], 0.5);
    notch(&mut rig, Modifiers::SHIFT);
    assert_eq!(rig.config().gains_db[3], 0.6);
}

#[test]
fn switching_away_from_unsaved_edits_can_be_undone() {
    let mut state = daemon_state();
    state.config.gains_db[0] = -8.0;
    let mut rig = Rig::new(DEFAULT_SIZE, state);
    rig.click("Warm Immersion");
    assert_eq!(rig.config().gains_db[0], 4.5);
    rig.click("Undo");
    assert_eq!(rig.config().gains_db[0], -8.0);
    assert_eq!(rig.config().preset_name, DEFAULT_PRESET_NAME);
}

#[test]
fn deleting_a_preset_can_be_undone() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Late night");
    rig.click("Delete Late night");
    assert!(rig.config().custom_presets.is_empty());
    rig.click("Undo");
    assert_eq!(rig.config().custom_presets.len(), 1);
}

#[test]
fn stale_daemon_replies_never_revert_a_newer_edit() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Balanced");
    rig.reply(daemon_state(), Origin::Poll);
    assert_eq!(rig.config().preset_name, "Balanced");

    // Later changes made elsewhere, such as the tray menu, do show up.
    let applied = DaemonState {
        config: rig.config().clone(),
        ..daemon_state()
    };
    rig.reply(applied, Origin::Apply);
    rig.frames(75);
    rig.reply(daemon_state(), Origin::Poll);
    assert_eq!(rig.config().preset_name, DEFAULT_PRESET_NAME);
}

#[test]
fn edits_made_while_the_service_is_down_are_sent_when_it_returns() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Warm Immersion");
    rig.applied();
    rig.events
        .send(WorkerEvent::Unreachable(Origin::Apply))
        .unwrap();
    rig.frames(75);
    assert!(rig.harness.query_by_label("Start service").is_some());

    rig.reply(daemon_state(), Origin::Poll);
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].preset_name, "Warm Immersion");
}

#[test]
fn lights_are_edited_by_selecting_them_on_the_station() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Station");
    rig.frames(10);
    rig.click("Sidetone button");
    rig.click("Violet");
    let lights = &rig.applied().pop().unwrap().lighting;
    assert_eq!(lights.button_colors[2], [165, 0, 255]);
    assert_eq!(
        lights.button_colors[0],
        crate::config::FACTORY_BUTTON_COLORS[0]
    );

    rig.click("Off");
    rig.frames(3);
    assert!(!rig.config().lighting.all_lights_enabled);
    assert!(!rig.config().lighting.volume_display);
    // Status cues stay available while the station is dark.
    rig.click("Alerts");
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Volume changes")
        .click();
    rig.frames(3);
    assert!(rig.applied().pop().unwrap().lighting.volume_display);
    rig.click("Light");
    rig.click("Turn lights on");
    assert!(rig.config().lighting.all_lights_enabled);
    assert!(rig.harness.query_by_label("Turn lights on").is_none());
}

#[test]
fn a_stuck_base_station_can_be_restarted_from_the_window() {
    let mut state = daemon_state();
    state.connection = ConnectionState::NotResponding;
    let mut rig = Rig::new(DEFAULT_SIZE, state);
    rig.frames(60);
    assert!(rig.harness.query_by_label("Restarting…").is_none());
    rig.click("Restart base station");
    rig.frames(5);
    let restarts = rig
        .cmds
        .try_iter()
        .filter(|c| matches!(c, WorkerCommand::RestartStation))
        .count();
    assert_eq!(restarts, 1);
    // One restart at a time: the button waits for the result.
    assert!(rig.harness.query_by_label("Restarting…").is_some());
    rig.events
        .send(WorkerEvent::StationRestarted(Ok("Base station restarted".into())))
        .unwrap();
    rig.frames(3);
    assert!(!rig.harness.state().restarting_station);
}

#[test]
fn the_headset_page_shows_the_app_version() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Settings");
    rig.frames(20);
    let label = format!("App version: {}", env!("CARGO_PKG_VERSION"));
    assert!(rig.harness.query_by_label(&label).is_some());
}

/// Every control must stay inside the window and clear of its neighbors at the smallest size.
#[test]
fn all_controls_fit_the_smallest_window() {
    let mut edited = daemon_state();
    edited.config.gains_db[4] = -3.0;
    edited.connection = ConnectionState::HeadsetSleeping;
    let mut rig = Rig::new(MIN_SIZE, edited.clone());
    rig.frames(60);
    let pages = ["Equalizer", "Headset", "Station", "Settings"];
    let tab_centers = pages.map(|page| {
        to_rect(rig.harness.get_by_role_and_label(Role::Button, page).raw_bounds())
            .center()
            .x
    });
    assert!(tab_centers.windows(2).all(|pair| pair[0] < pair[1]));
    for page in pages {
        if page != "Equalizer" {
            rig.click(page);
            rig.frames(15);
        }
        let check_layout = |rig: &Rig, tag: &str| {
            let mut seen: Vec<(String, Rect)> = Vec::new();
            for role in [
                Role::Button,
                Role::CheckBox,
                Role::RadioButton,
                Role::Slider,
            ] {
                for node in rig.harness.query_all_by_role(role) {
                    let name = node.label().unwrap_or_default();
                    // Rows further down the preset list are reached by scrolling.
                    let preset = |n: &str| {
                        BUILTIN_PRESETS.iter().any(|p| p.name == n) || n == "Late night"
                    };
                    if (page == "Equalizer" && preset(&name))
                        || name.starts_with("Delete ")
                        || name.starts_with("Restore original")
                        || name.starts_with("Bind ")
                        || name.starts_with("Clear ")
                        || name.starts_with("Enable ")
                        || name.starts_with("Assign ")
                        // The indicator list scrolls below its footer.
                        || (page == "Station" && in_indicator_list(&name))
                    {
                        continue;
                    }
                    let r = to_rect(node.raw_bounds());
                    assert!(
                        r.min.x >= 0.0 && r.min.y >= 0.0 && r.max.x <= 920.0 && r.max.y <= 640.0,
                        "{tag}: {name} leaves the window: {r:?}"
                    );
                    seen.push((name, r.shrink(1.0)));
                }
            }
            assert!(
                seen.len() >= 5,
                "{tag}: only {} controls found",
                seen.len()
            );
            for (i, (a, ra)) in seen.iter().enumerate() {
                for (b, rb) in &seen[i + 1..] {
                    assert!(!ra.intersects(*rb), "{tag}: {a} overlaps {b}");
                }
            }
        };
        check_layout(&rig, page);
        if page == "Equalizer" {
            rig.click("Slot settings");
            rig.frames(5);
            check_layout(&rig, "Equalizer (slot settings open)");
            rig.click("Done");
            rig.frames(5);
        }
        if page == "Station" {
            rig.click("Mic gain button");
            rig.frames(5);
            check_layout(&rig, "Station (key light)");
            rig.click("Action");
            rig.frames(5);
            check_layout(&rig, "Station (key action)");
            rig.click("Keys");
            rig.frames(5);
            check_layout(&rig, "Station (keyboard keys)");
            rig.click("Restore all 6 station keys");
            rig.frames(3);
            check_layout(&rig, "Station (confirm restore all)");
            rig.click("Cancel restore all");
            rig.frames(3);
            rig.click("Alerts");
            rig.frames(5);
            check_layout(&rig, "Station (alerts)");
            rig.click("More alerts");
            rig.frames(5);
            rig.click("Preview Game/Chat mix changes");
            rig.frames(3);
            check_layout(&rig, "Station (preview active)");
            rig.click("Light");
            rig.frames(5);
        }
        if page == "Headset" {
            rig.reply(daemon_state(), Origin::Poll);
            rig.frames(30);
            check_layout(&rig, "Headset (live)");
            rig.reply(edited.clone(), Origin::Poll);
        }
    }
}

#[test]
fn chat_mix_slider_center_double_click_and_physical_updates() {
    let mut state = daemon_state();
    state.chat_mix_level = Some(125);
    let mut rig = Rig::new(DEFAULT_SIZE, state);
    rig.click("Headset");
    rig.frames(15);
    rig.audio_sent();
    rig.applied();

    assert!(rig.harness.query_by_label("Game -3").is_some());

    // Center button resets to 128 (0).
    rig.click("Center balance");
    assert_eq!(rig.audio_sent(), [AudioChange::ChatMix { level: 128 }]);
    assert!(rig.harness.query_by_label("Centered (0)").is_some());

    // Wheel step moves discrete slider to Chat +1 (raw 129), and a stale poll must not revert it.
    let slider = to_rect(
        rig.harness
            .get_by_role_and_label(Role::Slider, "Game and chat balance")
            .raw_bounds(),
    );
    let pos = slider.center();
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    rig.frames(2);
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            modifiers: Modifiers::NONE,
        });
    rig.frames(10);
    assert_eq!(rig.audio_sent(), [AudioChange::ChatMix { level: 129 }]);
    rig.reply(daemon_state(), Origin::Poll);
    assert_eq!(rig.harness.state().state.chat_mix_level, Some(129));

    // Double-click on the balance slider resets immediately to Centered (128).
    rig.frames(75);
    let mut toward_game = daemon_state();
    toward_game.chat_mix_level = Some(123);
    rig.reply(toward_game, Origin::Poll);
    assert_eq!(rig.harness.state().state.chat_mix_level, Some(123));
    rig.audio_sent();
    for _ in 0..2 {
        for pressed in [true, false] {
            let events = &mut rig.harness.input_mut().events;
            events.push(egui::Event::PointerMoved(pos));
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            rig.frames(1);
        }
    }
    rig.frames(5);
    assert_eq!(rig.harness.state().state.chat_mix_level, Some(128));
    assert_eq!(
        rig.audio_sent().last(),
        Some(&AudioChange::ChatMix { level: 128 })
    );

    // Physical balance update from the station reaches the UI after grace with zero write loop.
    rig.frames(75);
    rig.audio_sent();
    let mut physical = daemon_state();
    physical.chat_mix_level = Some(124);
    rig.reply(physical, Origin::Poll);
    rig.frames(5);
    assert_eq!(rig.harness.state().state.chat_mix_level, Some(124));
    assert!(rig.harness.query_by_label("Game -4").is_some());
    assert!(rig.audio_sent().is_empty());
}

#[test]
fn playback_mute_toggle_works_when_eq_bypassed_and_reverts_on_rejection() {
    let mut bypassed = daemon_state();
    bypassed.connection = ConnectionState::Bypassed;
    bypassed.config.enabled = false;
    let mut rig = Rig::new(DEFAULT_SIZE, bypassed.clone());
    rig.click("Headset");
    rig.frames(15);
    rig.audio_sent();

    assert!(rig.harness.query_by_label("Audible").is_some());
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Mute playback")
        .click();
    rig.frames(3);
    assert_eq!(
        rig.audio_sent(),
        [AudioChange::PlaybackMute { muted: true }]
    );
    assert_eq!(rig.harness.state().state.playback_muted, Some(true));
    assert!(rig.harness.query_all_by_label("Muted").count() >= 2);

    // Confirm reply from daemon.
    let mut muted_state = bypassed.clone();
    muted_state.playback_muted = Some(true);
    rig.reply(muted_state.clone(), Origin::Audio(AudioField::Mute));
    rig.frames(2);
    assert_eq!(rig.harness.state().state.playback_muted, Some(true));

    // Toggle back to audible, then simulate daemon rejection (e.g. older daemon or readback fail).
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Mute playback")
        .click();
    rig.frames(2);
    assert_eq!(
        rig.audio_sent(),
        [AudioChange::PlaybackMute { muted: false }]
    );
    rig.events
        .send(WorkerEvent::Rejected(
            "Restart the background service to use this audio control".to_owned(),
            Origin::Audio(AudioField::Mute),
        ))
        .unwrap();
    rig.frames(2);
    // Poll refreshes true state from daemon without grace hiding the real value.
    rig.reply(muted_state, Origin::Poll);
    rig.frames(2);
    assert_eq!(rig.harness.state().state.playback_muted, Some(true));

    // Physical unmute event updates UI without emitting a write loop.
    rig.audio_sent();
    rig.reply(bypassed, Origin::Poll);
    rig.frames(5);
    assert_eq!(rig.harness.state().state.playback_muted, Some(false));
    assert!(rig.harness.query_by_label("Audible").is_some());
    assert!(rig.audio_sent().is_empty());
}

#[test]
fn freshness_shows_unknown_before_sync_cached_age_when_stale_and_recovers_live() {
    let now = 1_700_000_200u64;
    let mut initial = daemon_state();
    initial.connection = ConnectionState::Disconnected;
    initial.battery = None;
    initial.playback_volume = None;
    initial.playback_muted = None;
    initial.chat_mix_level = None;
    initial.last_sync_unix_seconds = None;
    initial.station_reads = 0;

    let mut rig = Rig::new(DEFAULT_SIZE, initial);
    rig.harness.state_mut().now_unix_override = Some(now);
    rig.click("Headset");
    rig.frames(15);
    rig.audio_sent();

    assert!(rig.harness.query_by_label("Not synced yet").is_some());
    assert_eq!(rig.harness.query_all_by_label("Unknown").count(), 2);

    // Live sync arrives -> switches to live display and enables controls.
    let mut live = daemon_state();
    live.last_sync_unix_seconds = Some(now);
    live.station_reads = 2;
    rig.reply(live.clone(), Origin::Poll);
    rig.frames(5);
    assert!(rig.harness.query_by_label("Live · synced just now").is_some());

    // Start a debounced slider edit, then disconnect before debounce completes: must NOT replay on reconnect.
    let pos = to_rect(
        rig.harness
            .get_by_role_and_label(Role::Slider, "Game and chat balance")
            .raw_bounds(),
    )
    .center();
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    rig.frames(1);
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            modifiers: Modifiers::NONE,
        });
    rig.frames(1);
    let mut stale = live.clone();
    stale.connection = ConnectionState::Error;
    stale.last_sync_unix_seconds = Some(now - 120);
    stale.last_message =
        "Retrying: no matching reply to the device info query; restart or replug the base station"
            .to_owned();
    rig.reply(stale, Origin::Poll);
    rig.frames(60);

    // Cached age is shown, actionable no-matching-reply notice appears, and controls are locked.
    assert!(
        rig.harness
            .query_by_label("Cached · last synced 2m ago")
            .is_some()
    );
    assert!(
        rig.harness
            .query_by_label("The base station sent no matching reply.")
            .is_some()
    );
    assert_eq!(
        rig.harness.query_all_by_label("Restart base station").count(),
        1
    );

    // Clicking disabled controls while stale sends nothing.
    rig.audio_sent();
    rig.harness.get_by_label("Center balance").click();
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Mute playback")
        .click();
    rig.frames(5);
    assert!(rig.audio_sent().is_empty());

    // Next verified response restores live state and never replays the cancelled edit.
    let mut recovered = live;
    recovered.last_sync_unix_seconds = Some(now);
    recovered.station_reads = 3;
    rig.reply(recovered, Origin::Poll);
    rig.frames(10);
    assert!(rig.harness.query_by_label("Live · synced just now").is_some());
    assert!(rig.audio_sent().is_empty());
}

#[test]
fn format_sync_age_covers_units() {
    assert_eq!(format_sync_age(1000, 1000), "just now");
    assert_eq!(format_sync_age(1000, 1004), "just now");
    assert_eq!(format_sync_age(1000, 1015), "15s ago");
    assert_eq!(format_sync_age(1000, 1180), "3m ago");
    assert_eq!(format_sync_age(1000, 8200), "2h ago");
    assert_eq!(format_sync_age(1000, 200_000), "2d ago");
}

#[test]
fn reduced_motion_preserves_headset_mixer_and_mute_controls() {
    let (cmd_tx, cmds) = mpsc::channel();
    let (_events, evt_rx) = mpsc::channel();
    let mut state = daemon_state();
    state.chat_mix_level = Some(125);
    let mut harness = Harness::builder()
        .with_size(Vec2::from(MIN_SIZE))
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| StudioApp::new(&cc.egui_ctx, state, cmd_tx, evt_rx, true));
    for _ in 0..10 {
        harness.step();
    }
    harness.get_by_label("Headset").click();
    for _ in 0..5 {
        harness.step();
    }
    let _: Vec<_> = cmds.try_iter().collect();
    assert_eq!(harness.state().mix.value, 0.2);
    harness.get_by_label("Center balance").click();
    for _ in 0..3 {
        harness.step();
    }
    let sent: Vec<_> = cmds
        .try_iter()
        .filter_map(|c| match c {
            WorkerCommand::SetAudio(change) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [AudioChange::ChatMix { level: 128 }]);
    assert_eq!(harness.state().mix.value, 0.5);

    harness
        .get_by_role_and_label(Role::CheckBox, "Mute microphone")
        .click();
    harness.step();
    assert!(cmds.try_iter().any(|cmd| matches!(
        cmd,
        WorkerCommand::SetMicrophone {
            change: MicrophoneChange::Mute(false),
            session: 101,
        }
    )));
}

#[test]
fn microphone_keyboard_edits_coalesce_and_sleep_cancels_the_unsent_edit() {
    let mut state = daemon_state();
    let mut rig = Rig::new(MIN_SIZE, state.clone());
    rig.click("Headset");
    rig.frames(15);
    rig.harness
        .get_by_role_and_label(Role::Slider, "Microphone gain")
        .focus();
    rig.frames(2);
    for _ in 0..3 {
        rig.harness.press_key(Key::ArrowRight);
        rig.frames(1);
    }
    assert!(rig.microphone_sent().is_empty());
    rig.frames(5);
    assert_eq!(rig.microphone_sent(), [(MicrophoneChange::Gain(13), 101)]);
    assert_eq!(
        rig.harness
            .get_by_role_and_label(Role::Slider, "Microphone gain")
            .numeric_value(),
        Some(65.0)
    );

    // Keep only the latest local value while waiting for the first readback.
    for _ in 0..2 {
        rig.harness.press_key(Key::ArrowRight);
        rig.frames(1);
    }
    rig.frames(5);
    assert!(rig.microphone_sent().is_empty());
    state.microphone.as_mut().unwrap().settings.gain = 13;
    rig.reply(state.clone(), Origin::Audio(AudioField::Microphone));
    assert_eq!(rig.microphone_sent(), [(MicrophoneChange::Gain(15), 101)]);

    // A queued local edit must not be sent after sleep, even if a newer session has values again.
    rig.harness.press_key(Key::ArrowRight);
    rig.frames(1);
    let mut sleeping = state.clone();
    sleeping.connection = ConnectionState::HeadsetSleeping;
    rig.reply(sleeping, Origin::Poll);
    assert!(
        rig.harness
            .get_by_role_and_label(Role::CheckBox, "Mute microphone")
            .is_disabled()
    );
    state.microphone.as_mut().unwrap().session = 102;
    rig.reply(state, Origin::Audio(AudioField::Microphone));
    rig.frames(8);
    assert!(rig.microphone_sent().is_empty());
}

#[test]
fn microphone_and_tray_follow_the_same_confirmed_state_and_monitoring_remembers_level() {
    use crate::tray::menu::tray_microphone_action;

    let mut state = daemon_state();
    let mut rig = Rig::new(DEFAULT_SIZE, state.clone());
    rig.click("Headset");
    rig.frames(15);
    assert!(rig.harness.query_by_label("Mic muted").is_some());
    assert_eq!(
        tray_microphone_action(state.live_microphone()).0,
        "Unmute microphone (muted)"
    );
    let mute = rig
        .harness
        .get_by_role_and_label(Role::CheckBox, "Mute microphone");
    assert_eq!(mute.toggled(), Some(Toggled::True));
    mute.click();
    rig.frames(3);
    assert_eq!(
        rig.microphone_sent(),
        [(MicrophoneChange::Mute(false), 101)]
    );
    assert!(
        rig.harness.query_by_label("Mic muted").is_some(),
        "wait for readback"
    );

    rig.events
        .send(WorkerEvent::Rejected(
            "The headset did not confirm the microphone change".to_owned(),
            Origin::Audio(AudioField::Microphone),
        ))
        .unwrap();
    rig.frames(1);
    assert!(
        rig.harness
            .get_by_role_and_label(Role::CheckBox, "Mute microphone")
            .is_disabled()
    );

    // A read after a physical button action updates both surfaces without another write.
    state.microphone.as_mut().unwrap().muted = false;
    rig.reply(state.clone(), Origin::Poll);
    assert!(rig.harness.query_by_label("Mic on").is_some());
    assert_eq!(
        tray_microphone_action(state.live_microphone()).0,
        "Mute microphone (live)"
    );
    assert!(rig.microphone_sent().is_empty());

    for enabled in [false, true] {
        let switch = rig
            .harness
            .get_by_role_and_label(Role::CheckBox, "Sidetone");
        assert_eq!(switch.toggled(), Some(if enabled { Toggled::False } else { Toggled::True }));
        switch.click();
        rig.frames(3);
        assert_eq!(
            rig.microphone_sent(),
            [(MicrophoneChange::Monitoring(enabled), 101)]
        );
        state.microphone.as_mut().unwrap().settings.monitoring = enabled;
        rig.reply(state.clone(), Origin::Audio(AudioField::Microphone));
        let slider = rig
            .harness
            .get_by_role_and_label(Role::Slider, "Sidetone level");
        assert_eq!(slider.is_disabled(), !enabled);
        assert_eq!(slider.numeric_value(), Some(40.0));
        assert!(
            rig.harness
                .query_by_label(if enabled { "40%" } else { "40% saved" })
                .is_some()
        );
    }
}

#[test]
fn a_daemon_without_microphone_state_leaves_controls_disabled() {
    let mut json = serde_json::to_value(daemon_state()).unwrap();
    json.as_object_mut().unwrap().remove("microphone");
    let legacy: DaemonState = serde_json::from_value(json).unwrap();
    let mut rig = Rig::new(MIN_SIZE, legacy);
    rig.click("Headset");
    rig.frames(15);
    for label in [
        "Mute microphone",
        "Microphone gain",
        "Sidetone",
        "Sidetone level",
    ] {
        let disabled = rig
            .harness
            .query_all_by_label(label)
            .filter(|node| [Role::CheckBox, Role::Slider, Role::Button].contains(&node.role()))
            .collect::<Vec<_>>();
        assert_eq!(disabled.len(), 1, "{label}");
        assert!(disabled[0].is_disabled(), "{label}");
    }
    assert!(rig.microphone_sent().is_empty());
}

#[test]
fn onboard_profile_slots_select_distinct_from_write_customize_and_restore_backup() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.applied();

    // Clicking Slot 2 sends SelectSlot(2) ONLY (distinct from ApplyConfig/WriteSlot).
    rig.click("Slot 2");
    let cmds = rig.profile_cmds();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(cmds[0], WorkerCommand::SelectSlot(2)));
    assert_eq!(rig.config().onboard_slot, 2);
    assert_eq!(rig.config().gains_db, builtin_gains("FPS Footsteps"));

    // Clicking Slot 2 again while already active sends nothing.
    rig.click("Slot 2");
    assert!(rig.profile_cmds().is_empty());

    // Confirm daemon switched to Slot 2.
    let mut slot2_state = daemon_state();
    slot2_state.config.select_active_slot(2, Some(builtin_gains("FPS Footsteps")));
    slot2_state.onboard_profiles.as_mut().unwrap().confirmed_active_slot = Some(2);
    rig.reply(slot2_state, Origin::Profile);

    // Pick a light color in Slot settings.
    rig.click("Slot settings");
    rig.frames(3);
    rig.click("Slot color Violet");
    rig.frames(3);
    let sent = rig.applied().pop().unwrap();
    assert_eq!(sent.slot_color(2), [165, 0, 255]);
    assert_eq!(sent.slot_color(1), crate::config::DEFAULT_SLOT_COLORS[0]);

    // Deliberate 2-step backup restore requires explicit confirmation.
    rig.click("Restore backup");
    rig.frames(2);
    assert!(rig.profile_cmds().is_empty());
    rig.click("Confirm restore");
    rig.frames(2);
    let restore_cmds = rig.profile_cmds();
    assert_eq!(restore_cmds.len(), 1);
    assert!(matches!(restore_cmds[0], WorkerCommand::RestoreOnboardBackup));
}

#[test]
fn unsaved_edit_flushes_to_original_slot_on_physical_wheel_switch_and_undo_is_slot_scoped() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    let slot1_before = rig.config().gains_db;
    let slot2_curve = builtin_gains("FPS Footsteps");

    // Start a debounced wheel edit on Slot 1 (32 Hz) without waiting for debounce to flush.
    let pos = to_rect(rig.harness.get_by_label("32 Hz").raw_bounds()).center();
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    rig.frames(1);
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            modifiers: Modifiers::NONE,
        });
    rig.frames(1);
    assert_eq!(rig.config().gains_db[0], 0.5);
    assert_eq!(rig.harness.state().dirty_slot, Some(1));

    // Before debounce finishes, physical station wheel switches to Slot 2!
    let mut wheel_to_2 = daemon_state();
    wheel_to_2.config.select_active_slot(2, Some(slot2_curve));
    wheel_to_2.onboard_profiles.as_mut().unwrap().confirmed_active_slot = Some(2);
    rig.reply(wheel_to_2, Origin::Poll);
    rig.frames(3);

    // Slot 1's unsaved edit must flush strictly to Slot 1 (activate=false) and NEVER leak to Slot 2!
    let cmds = rig.profile_cmds();
    assert!(cmds.iter().any(|c| matches!(
        c,
        WorkerCommand::WriteSlot {
            slot: 1,
            activate: false,
            gains_db,
            ..
        } if (gains_db[0] - 0.5).abs() < 0.01
    )));
    assert_eq!(rig.config().onboard_slot, 2);
    assert_eq!(rig.config().gains_db, slot2_curve);

    // Undo on Slot 2 is empty (cannot corrupt Slot 2 with Slot 1's undo snapshot!).
    assert!(!rig.harness.state().active_eq_history().can_undo());

    // Switching back to Slot 1 preserves Slot 1's undo history cleanly.
    rig.click("Slot 1");
    assert!(rig.harness.state().active_eq_history().can_undo());
    rig.click("Undo (Ctrl+Z)");
    assert_eq!(rig.config().gains_db, slot1_before);
}

#[test]
fn invalid_slot_blocks_editing_and_reduced_motion_supports_slot_selection() {
    let mut state = daemon_state();
    let profiles = state.onboard_profiles.as_mut().unwrap();
    profiles.slots[2].status = SlotSyncStatus::Invalid;
    profiles.slots[2].error = Some("Slot 3 validation failed".to_owned());
    profiles.ready_to_write = false;
    profiles.write_block_reason = Some("Slot 3 validation failed".to_owned());

    let (cmd_tx, cmds) = mpsc::channel();
    let (_events, evt_rx) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(Vec2::from(MIN_SIZE))
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| StudioApp::new(&cc.egui_ctx, state, cmd_tx, evt_rx, true));
    for _ in 0..10 {
        harness.step();
    }
    let _: Vec<_> = cmds.try_iter().collect();

    // Invalid Slot 3 button is disabled and clicking it sends nothing.
    assert!(harness.get_by_label("Slot 3").is_disabled());
    harness.get_by_label("Slot 3").click();
    harness.step();
    assert!(cmds.try_iter().next().is_none());

    // Valid Slot 2 can still be selected under reduced motion.
    harness.get_by_label("Slot 2").click();
    harness.step();
    assert!(cmds.try_iter().any(|c| matches!(c, WorkerCommand::SelectSlot(2))));
}

#[test]
fn older_daemon_without_onboard_profiles_shows_unknown_and_disables_backup_restore() {
    let mut json = serde_json::to_value(daemon_state()).unwrap();
    json.as_object_mut().unwrap().remove("onboard_profiles");
    let legacy: DaemonState = serde_json::from_value(json).unwrap();
    assert!(legacy.onboard_profiles.is_none());

    let mut rig = Rig::new(MIN_SIZE, legacy);
    assert_eq!(rig.harness.state().slot_status(1), SlotSyncStatus::Unknown);
    assert_eq!(rig.harness.state().slot_status(2), SlotSyncStatus::Unknown);
    assert_eq!(rig.harness.state().slot_status(3), SlotSyncStatus::Unknown);

    rig.click("Slot settings");
    rig.frames(3);
    assert!(rig.harness.get_by_label("Restore backup").is_disabled());
}

#[test]
fn smart_indicators_stealth_battery_action_and_local_preview_preserve_saved_lighting() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Station");
    rig.frames(10);
    rig.applied();

    // Stealth sits next to On and Off on the station itself, then pick alerts.
    rig.click("Stealth");
    rig.frames(3);
    rig.click("Alerts");
    rig.frames(5);
    assert!(rig.config().lighting.stealth_mode);
    assert!(!rig.config().lighting.all_lights_enabled);
    assert!(
        rig.harness
            .get_by_role_and_label(Role::CheckBox, "Keep them lit")
            .is_disabled()
    );

    // Each switch flips exactly its own alert.
    let before = rig.config().lighting.clone();
    rig.click("More alerts");
    for cue in INDICATOR_CUES {
        rig.harness
            .get_by_role_and_label(Role::CheckBox, cue)
            .click();
        rig.frames(2);
    }
    let lights = &rig.config().lighting;
    let (was, now) = (&before.indicators, &lights.indicators);
    assert_eq!(lights.volume_display, !before.volume_display);
    assert_eq!(now.mic_mute, !was.mic_mute);
    assert_eq!(now.sidetone, !was.sidetone);
    assert_eq!(now.chat_mix, !was.chat_mix);
    assert_eq!(now.profile_switch, !was.profile_switch);
    assert_eq!(now.low_battery, !was.low_battery);
    assert_eq!(now.rf_disconnect, !was.rf_disconnect);
    assert_eq!(now.charging_complete, !was.charging_complete);
    assert_eq!(now.battery_check, was.battery_check);

    // Pick remap-safe indicator key positions by physical key number.
    rig.click("Mic mute indicator on Key 5");
    rig.click("Sidetone indicator on Key 4");
    assert_eq!(rig.config().lighting.indicators.mic_mute_key, 5);
    assert_eq!(rig.config().lighting.indicators.sidetone_key, 4);

    // Interactive local Preview must NEVER mutate saved lighting config or issue ApplyConfig IPC!
    let saved_before_preview = rig.config().clone();
    rig.applied();
    for cue in INDICATOR_CUES {
        let button = format!("Preview {cue}");
        rig.click(&button);
        assert!(rig.harness.state().preview_cue.is_some());
        assert!(
            rig.cmds
                .try_iter()
                .any(|c| matches!(c, WorkerCommand::PreviewCue(_))),
            "previewing `{button}` also plays it on the base station"
        );
        assert_eq!(
            *rig.config(),
            saved_before_preview,
            "previewing `{button}` must never alter saved config"
        );
        assert!(
            rig.applied().is_empty(),
            "previewing `{button}` must never send ApplyConfig to hardware"
        );
    }
    // Pressing the playing preview again stops it; otherwise it ends after 2 seconds.
    rig.click("Preview Charging finishes");
    assert!(rig.harness.state().preview_cue.is_none());
    rig.click("Preview Battery is low");
    rig.frames(75);
    assert!(rig.harness.state().preview_cue.is_none());
    assert_eq!(*rig.config(), saved_before_preview);
}

#[test]
fn reduced_motion_preserves_smart_indicators_and_local_preview() {
    let state = daemon_state();
    let (cmd_tx, cmds) = mpsc::channel();
    let (_events, evt_rx) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(Vec2::from(MIN_SIZE))
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| StudioApp::new(&cc.egui_ctx, state, cmd_tx, evt_rx, true));
    for _ in 0..10 {
        harness.step();
    }
    harness.get_by_label("Station").click();
    harness.step();
    harness.get_by_label("Alerts").click();
    harness.step();
    let _: Vec<_> = cmds.try_iter().collect();

    harness.get_by_label("Preview Battery is low").click();
    harness.step();
    let preview = harness.state().preview_cue.as_ref().unwrap();
    assert!(
        !preview.is_animated(&harness.state().state.config.lighting, true),
        "reduced motion must freeze animated pulse preview frames"
    );
    // The preview also plays on the station, and nothing is saved.
    assert!(
        cmds.try_iter()
            .all(|c| matches!(c, WorkerCommand::PreviewCue(_) | WorkerCommand::PollState))
    );
}

#[test]
fn actions_mode_edits_applies_cancels_restores_station_keys_and_configures_global_shortcuts() {
    use crate::shortcuts::{ShortcutAction, ShortcutKey};

    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Station");
    rig.frames(10);
    rig.click("Mic gain button");
    rig.click("Action");
    rig.frames(5);
    rig.applied();

    // The live onboard K1..K6 editor starts synced: Apply and Cancel only appear with changes.
    assert!(rig.harness.query_by_label("Apply").is_none());
    assert!(rig.harness.query_by_label("Cancel").is_none());
    assert!(!rig.harness.get_by_label("Restore Key 1").is_disabled());
    assert!(
        !rig.harness
            .get_by_label("Restore all 6 station keys")
            .is_disabled()
    );

    // Select K4 (bottom-left; factory Tap = Playback mute), stage draft Mic mute, confirm zero IPC yet.
    rig.click("Mute button");
    assert_eq!(rig.harness.state().zone, Zone::Button(3));
    rig.click("Mic");
    rig.click("Assign Mic mute");
    assert!(rig.harness.state().has_button_draft_changes());
    assert!(!rig.harness.get_by_label("Apply").is_disabled());
    assert!(!rig.harness.get_by_label("Cancel").is_disabled());
    assert!(
        !rig.cmds
            .try_iter()
            .any(|c| matches!(c, WorkerCommand::WriteStationButtons(_))),
        "staging a draft key action must not write to hardware until Apply"
    );

    // Cancel discards uncommitted draft cleanly without sending IPC.
    rig.click("Cancel");
    assert!(!rig.harness.state().has_button_draft_changes());
    assert!(rig.harness.query_by_label("Apply").is_none());

    // Edit K1 Hold gesture to Key F13 (leaving K1 Tap/Double and K2..K6 completely untouched) and Apply.
    rig.click("Mic gain button");
    assert_eq!(rig.harness.state().zone, Zone::Button(0));
    rig.click("Hold");
    assert_eq!(rig.harness.state().selected_gesture, StationGesture::Hold);
    rig.click("Keys");
    rig.click("Assign Key F13");
    assert!(rig.harness.state().has_button_draft_changes());
    let _: Vec<_> = rig.cmds.try_iter().collect();

    rig.click("Apply");
    let written_records = rig
        .cmds
        .try_iter()
        .find_map(|c| match c {
            WorkerCommand::WriteStationButtons(records) => Some(records),
            _ => None,
        })
        .expect("Apply must dispatch WriteStationButtons");
    let written = StationButtonTable::from_raw_records(written_records.clone());
    assert_eq!(written.records.len(), 18);
    assert_eq!(
        written.get(1, StationGesture::Hold).unwrap().action(),
        StationAction::Keyboard(HidKeyboardKey(0x68))
    );
    assert_eq!(
        written.get(1, StationGesture::Tap).unwrap().action(),
        StationAction::MediaDac(MediaDacAction::MicGainPage),
        "other gestures on the edited key must remain untouched"
    );
    assert_eq!(
        written.get(4, StationGesture::Tap).unwrap().action(),
        StationAction::MediaDac(MediaDacAction::PlaybackMute),
        "other station keys must remain untouched"
    );

    // Daemon confirms write -> draft clears cleanly.
    let mut updated = daemon_state();
    updated.station_buttons.as_mut().unwrap().records = written_records;
    rig.reply(updated, Origin::Buttons);
    assert!(!rig.harness.state().has_button_draft_changes());

    // Assign Mic mute to K1 Tap: the automatic mic light already follows it, so nothing to link.
    rig.click("Tap");
    rig.click("Assign Mic mute");
    assert_eq!(rig.config().lighting.indicators.mic_mute_key, 0);
    assert!(rig.harness.query_by_label("Link Mic LED").is_none());
    // With the light fixed on another key, the explicit opt-in chip appears and links K1.
    rig.harness
        .state_mut()
        .state
        .config
        .lighting
        .indicators
        .choose_mic_mute_key(4);
    rig.frames(2);
    rig.click("Link Mic LED");
    assert_eq!(rig.config().lighting.indicators.mic_mute_key, 1);
    assert!(rig.config().lighting.indicators.mic_mute_key_chosen);
    rig.click("Cancel");

    // Restore single key sends RestoreStationKey (uses backup when present -> factory=false).
    let _: Vec<_> = rig.cmds.try_iter().collect();
    rig.click("Restore Key 1");
    assert!(rig.cmds.try_iter().any(|c| matches!(
        c,
        WorkerCommand::RestoreStationKey {
            key: 1,
            factory: false
        }
    )));
    rig.reply(daemon_state(), Origin::Buttons);

    // Restore all 6 uses 2-step confirmation before dispatching RestoreAllStationKeys.
    let _: Vec<_> = rig.cmds.try_iter().collect();
    rig.click("Restore all 6 station keys");
    assert!(
        !rig.cmds
            .try_iter()
            .any(|c| matches!(c, WorkerCommand::RestoreAllStationKeys { .. }))
    );
    rig.click("Confirm restore all 6 keys");
    assert!(rig.cmds.try_iter().any(|c| matches!(
        c,
        WorkerCommand::RestoreAllStationKeys { factory: false }
    )));
    rig.reply(daemon_state(), Origin::Buttons);

    // PC global shortcuts live in Settings. They start disabled.
    rig.click("Settings");
    rig.frames(5);
    assert!(!rig.config().shortcuts.enabled);
    assert!(rig.harness.get_by_label("Clear all shortcuts").is_disabled());

    // Opt in to global shortcuts.
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Enable global shortcuts")
        .click();
    rig.frames(3);
    assert!(rig.config().shortcuts.enabled);
    assert!(rig.applied().pop().unwrap().shortcuts.enabled);

    let press_key = |rig: &mut Rig, key: Key, modifiers: Modifiers| {
        rig.harness.input_mut().modifiers = modifiers;
        rig.harness.input_mut().events.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        });
        rig.frames(1);
        rig.harness.input_mut().events.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers,
        });
        rig.harness.input_mut().modifiers = Modifiers::NONE;
        rig.frames(2);
    };

    // Capture a shortcut for Mute microphone: bare `M` is rejected, `Ctrl+Alt+M` is accepted.
    rig.click("Bind Mute microphone");
    assert_eq!(
        rig.harness.state().capturing_shortcut,
        Some(ShortcutAction::MuteMicrophone),
        "clicking Bind Mute microphone should enter capture mode"
    );
    press_key(&mut rig, Key::M, Modifiers::NONE);
    assert!(
        rig.config()
            .shortcuts
            .binding_for(ShortcutAction::MuteMicrophone)
            .is_none(),
        "bare typing keys must be rejected"
    );

    press_key(&mut rig, Key::M, Modifiers::CTRL | Modifiers::ALT);
    let mute_binding = rig
        .config()
        .shortcuts
        .binding_for(ShortcutAction::MuteMicrophone)
        .copied()
        .expect("Ctrl+Alt+M should bind");
    assert!(mute_binding.enabled);
    assert_eq!(mute_binding.combo.key, ShortcutKey::M);
    assert!(mute_binding.combo.modifiers.ctrl && mute_binding.combo.modifiers.alt);
    assert!(!rig.applied().is_empty());

    // Binding the same combo to Toggle playback mute surfaces a deterministic duplicate conflict.
    rig.click("Bind Toggle playback mute");
    press_key(&mut rig, Key::M, Modifiers::CTRL | Modifiers::ALT);
    assert_eq!(
        rig.config()
            .shortcuts
            .duplicate_conflict_for(ShortcutAction::MuteMicrophone),
        Some(ShortcutAction::TogglePlaybackMute)
    );

    // Pressing Escape cancels capture without changing existing bindings.
    rig.click("Bind Unmute microphone");
    assert_eq!(
        rig.harness.state().capturing_shortcut,
        Some(ShortcutAction::UnmuteMicrophone)
    );
    press_key(&mut rig, Key::Escape, Modifiers::NONE);
    assert_eq!(rig.harness.state().capturing_shortcut, None);
    assert!(
        rig.config()
            .shortcuts
            .binding_for(ShortcutAction::UnmuteMicrophone)
            .is_none()
    );

    // Clearing the duplicate resolves the conflict cleanly.
    rig.click("Clear Toggle playback mute");
    assert_eq!(
        rig.config()
            .shortcuts
            .duplicate_conflict_for(ShortcutAction::MuteMicrophone),
        None
    );

    // The remaining binding is untouched by clearing the other one.
    assert!(
        rig.config()
            .shortcuts
            .binding_for(ShortcutAction::MuteMicrophone)
            .unwrap()
            .enabled
    );

    // Clear all removes remaining bindings cleanly.
    rig.click("Clear all shortcuts");
    assert!(rig.config().shortcuts.bindings.is_empty());
}

#[test]
fn actions_mode_handles_older_daemon_unsupported_firmware_and_smallest_window_reduced_motion() {
    let mut json = serde_json::to_value(daemon_state()).unwrap();
    json.as_object_mut().unwrap().remove("shortcuts");
    json.as_object_mut().unwrap().remove("station_buttons");
    let mut legacy: DaemonState = serde_json::from_value(json).unwrap();
    legacy.mcu_fw = Some(24000); // Below MIN_HW_EQ_MCU_FW (24870)
    assert!(legacy.shortcuts.is_none());
    assert!(legacy.station_buttons.is_none());

    let (cmd_tx, cmds) = mpsc::channel();
    let (_events, evt_rx) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(Vec2::from(MIN_SIZE))
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| StudioApp::new(&cc.egui_ctx, legacy, cmd_tx, evt_rx, true));
    for _ in 0..10 {
        harness.step();
    }
    harness.get_by_label("Station").click();
    harness.step();
    harness.get_by_label("Action").click();
    harness.step();
    harness.get_by_label("Mic gain button").click();
    harness.step();

    // Hardware remap remains strictly disabled on unsupported firmware / older daemon and sends zero commands.
    assert!(harness.query_by_label("Apply").is_none());
    assert!(harness.get_by_label("Restore Key 1").is_disabled());
    assert!(harness.get_by_label("Restore all 6 station keys").is_disabled());
    assert!(harness.get_by_label("Assign Mic mute").is_disabled());

    // Shortcuts tab surfaces older-daemon notice without claiming shortcuts are active.
    harness.get_by_label("Settings").click();
    harness.step();
    assert!(
        harness
            .query_by_label("Restart the background service to activate global shortcuts.")
            .is_some()
    );
    let _: Vec<_> = cmds.try_iter().collect();
}

// ---- WP-J: Accessibility and About ----

/// Controls a screen reader would reach (focusable or clickable) that it could not name.
fn unnamed_controls(rig: &Rig, view: &str) -> Vec<String> {
    use egui_kittest::kittest::By;
    rig.harness
        .query_all(By::new().predicate(|node| {
            let name = if node.role() == Role::Label {
                node.value()
            } else {
                node.label()
            };
            (node.is_focusable() || node.is_clickable())
                && name.is_none_or(|n| n.trim().is_empty())
        }))
        .map(|node| format!("{view}: {:?} at {:?}", node.role(), node.raw_bounds()))
        .collect()
}

#[test]
fn every_control_on_every_page_has_an_accessible_name() {
    use egui_kittest::kittest::By;
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    let mut unnamed = Vec::new();
    let mut checked = 0;
    let mut check = |rig: &Rig, view: &str| {
        checked += rig
            .harness
            .query_all(By::new().predicate(|n| n.is_focusable()))
            .count();
        unnamed.extend(unnamed_controls(rig, view));
    };
    for page in ["Equalizer", "Headset", "Station", "Settings"] {
        rig.harness.get_by_role_and_label(Role::Button, page).click();
        rig.frames(15);
        check(&rig, page);
        if page == "Station" {
            rig.click("Mic gain button");
            for tab in ["Light", "Action", "Alerts"] {
                rig.click(tab);
                rig.frames(10);
                check(&rig, &format!("Station > {tab}"));
            }
        }
    }
    assert!(checked > 100, "only {checked} controls found");
    assert!(unnamed.is_empty(), "controls without a name:\n{}", unnamed.join("\n"));
}

#[test]
fn about_shows_the_version_and_opens_the_release_notes_in_the_browser() {
    use egui_kittest::kittest::By;
    assert_eq!(
        settings::RELEASES_URL,
        "https://github.com/uaspro/hyperx-eq/releases"
    );
    for size in [DEFAULT_SIZE, MIN_SIZE] {
        let mut rig = Rig::new(size, daemon_state());
        rig.harness
            .get_by_role_and_label(Role::Button, "Settings")
            .click();
        rig.frames(15);
        let version = format!("App version: {}", env!("CARGO_PKG_VERSION"));
        assert!(rig.harness.query_by_label(&version).is_some());

        // The action fits the window and stays clear of the rows and controls around it.
        let notes = to_rect(
            rig.harness
                .get_by_role_and_label(Role::Button, "Release notes")
                .raw_bounds(),
        );
        let window = Rect::from_min_size(Pos2::ZERO, Vec2::from(size));
        assert!(window.contains_rect(notes), "{size:?}: {notes:?} leaves the window");
        let neighbors: Vec<_> = rig
            .harness
            .query_all(By::new().predicate(|n| {
                matches!(
                    n.role(),
                    Role::Label | Role::Button | Role::CheckBox | Role::TextInput
                ) && n.label().as_deref() != Some("Release notes")
            }))
            .collect();
        assert!(neighbors.len() > 20, "{size:?}: only {} neighbors", neighbors.len());
        for node in neighbors {
            let r = to_rect(node.raw_bounds());
            assert!(
                !r.shrink(1.0).intersects(notes.shrink(1.0)),
                "{size:?}: Release notes overlaps {:?} {:?}",
                node.label(),
                node.value()
            );
        }

        // Clicking asks the opener for the releases page once; the window itself stays offline.
        let _: Vec<_> = rig.cmds.try_iter().collect();
        rig.click("Release notes");
        let opened: Vec<String> = rig
            .cmds
            .try_iter()
            .filter_map(|c| match c {
                WorkerCommand::OpenUrl(url) => Some(url),
                _ => None,
            })
            .collect();
        assert_eq!(opened, ["https://github.com/uaspro/hyperx-eq/releases"]);
    }
}

// ---- WP-B: Headset page ----

/// Kept in a module so its helpers cannot clash with other blocks in this file.
mod headset_page {
    use super::*;

    /// A rig already on the Headset page, optionally with reduced motion.
    fn headset_rig(size: [f32; 2], state: DaemonState, reduced_motion: bool) -> Rig {
        let (cmd_tx, cmds) = mpsc::channel();
        let (events, evt_rx) = mpsc::channel();
        let harness = Harness::builder()
            .with_size(Vec2::from(size))
            .with_step_dt(1.0 / 30.0)
            .build_eframe(move |cc| {
                StudioApp::new(&cc.egui_ctx, state, cmd_tx, evt_rx, reduced_motion)
            });
        let mut rig = Rig {
            harness,
            cmds,
            events,
        };
        rig.frames(45);
        rig.click("Headset");
        rig.frames(15);
        let _: Vec<_> = rig.cmds.try_iter().collect();
        rig
    }

    fn volume_slider(rig: &Rig) -> Rect {
        to_rect(
            rig.harness
                .get_by_role_and_label(Role::Slider, "Headset volume")
                .raw_bounds(),
        )
    }

    /// Where the thumb of the volume slider sits for `percent`.
    fn volume_x(slider: Rect, percent: f32) -> f32 {
        egui::remap(percent, 0.0..=100.0, slider.left() + 8.0..=slider.right() - 8.0)
    }

    fn press(rig: &mut Rig, pos: Pos2, pressed: bool) {
        rig.harness.input_mut().events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        rig.frames(1);
    }

    fn move_pointer(rig: &mut Rig, pos: Pos2) {
        rig.harness
            .input_mut()
            .events
            .push(egui::Event::PointerMoved(pos));
        rig.frames(1);
    }

    fn wheel(rig: &mut Rig, notches: f32) {
        rig.harness.input_mut().events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, notches),
            modifiers: Modifiers::NONE,
        });
        rig.frames(1);
    }

    #[test]
    fn headset_volume_drag_sends_one_debounced_level_per_gesture() {
        let mut rig = headset_rig(DEFAULT_SIZE, daemon_state(), false);
        let before = rig.config().clone();
        let slider = volume_slider(&rig);
        let y = slider.center().y;
        assert_eq!(
            rig.harness
                .get_by_role_and_label(Role::Slider, "Headset volume")
                .numeric_value(),
            Some(80.0)
        );

        // Grab the thumb at 80 % and drag it to 40 %, one 5 % step per frame.
        let grab = Pos2::new(volume_x(slider, 80.0), y);
        move_pointer(&mut rig, grab);
        press(&mut rig, grab, true);
        for percent in (40..80).step_by(5).rev() {
            move_pointer(&mut rig, Pos2::new(volume_x(slider, percent as f32), y));
            assert!(rig.gains_sent().is_empty(), "nothing is sent mid-gesture");
        }
        assert_eq!(rig.harness.state().state.playback_volume, Some(40));
        press(&mut rig, Pos2::new(volume_x(slider, 40.0), y), false);
        rig.frames(10);
        assert_eq!(rig.gains_sent(), [40]);
        assert_eq!(*rig.config(), before, "volume lives in the headset, not in config");

        // Pressing away from the thumb moves it there, still with a single send.
        let at = Pos2::new(volume_x(slider, 20.0), y);
        move_pointer(&mut rig, at);
        press(&mut rig, at, true);
        press(&mut rig, at, false);
        rig.frames(10);
        assert_eq!(rig.gains_sent(), [20]);
    }

    #[test]
    fn headset_volume_scroll_and_keys_send_one_debounced_level_per_gesture() {
        let mut rig = headset_rig(DEFAULT_SIZE, daemon_state(), false);
        let slider = volume_slider(&rig);
        move_pointer(&mut rig, slider.center());
        rig.frames(2);

        // Three notches up in quick succession become one send of the final level.
        for _ in 0..3 {
            wheel(&mut rig, 1.0);
        }
        assert!(rig.gains_sent().is_empty());
        rig.frames(6);
        assert_eq!(rig.gains_sent(), [95]);
        wheel(&mut rig, -1.0);
        rig.frames(6);
        assert_eq!(rig.gains_sent(), [90]);

        // A poll answered before the headset took the change must not move the slider back.
        rig.reply(daemon_state(), Origin::Poll);
        assert_eq!(rig.harness.state().state.playback_volume, Some(90));

        // Arrow keys step 5 % and coalesce the same way; Home and End jump to the ends.
        move_pointer(&mut rig, Pos2::ZERO);
        rig.harness
            .get_by_role_and_label(Role::Slider, "Headset volume")
            .focus();
        rig.frames(2);
        for key in [Key::ArrowLeft, Key::ArrowLeft, Key::ArrowDown] {
            rig.harness.press_key(key);
            rig.frames(1);
        }
        assert!(rig.gains_sent().is_empty());
        rig.frames(6);
        assert_eq!(rig.gains_sent(), [75]);
        for (key, expected) in [(Key::ArrowUp, 80), (Key::Home, 0), (Key::End, 100)] {
            rig.harness.press_key(key);
            rig.frames(8);
            assert_eq!(rig.gains_sent(), [expected], "{key:?}");
        }

        // The station knob still wins once the edit has settled.
        rig.frames(75);
        let mut turned = daemon_state();
        turned.playback_volume = Some(30);
        rig.reply(turned, Origin::Poll);
        assert_eq!(rig.harness.state().state.playback_volume, Some(30));
        assert!(rig.gains_sent().is_empty());
    }

    #[test]
    fn headset_volume_sends_nothing_while_offline_or_cached() {
        let try_every_gesture = |rig: &mut Rig| {
            let slider = volume_slider(rig);
            let node = rig
                .harness
                .get_by_role_and_label(Role::Slider, "Headset volume");
            assert!(node.is_disabled());
            node.focus();
            rig.frames(2);
            rig.harness.press_key(Key::End);
            rig.frames(1);
            let at = Pos2::new(volume_x(slider, 100.0), slider.center().y);
            move_pointer(rig, at);
            press(rig, at, true);
            press(rig, at, false);
            wheel(rig, 1.0);
            rig.frames(10);
            assert!(rig.gains_sent().is_empty());
        };

        // Asleep: the cached level is shown but locked.
        let mut asleep = daemon_state();
        asleep.connection = ConnectionState::HeadsetSleeping;
        let mut rig = headset_rig(MIN_SIZE, asleep, false);
        try_every_gesture(&mut rig);
        assert_eq!(rig.harness.state().state.playback_volume, Some(80));

        // Never seen: nothing to show and nothing to send.
        let mut unknown = daemon_state();
        unknown.connection = ConnectionState::Disconnected;
        unknown.playback_volume = None;
        unknown.last_sync_unix_seconds = None;
        let mut rig = headset_rig(MIN_SIZE, unknown, false);
        try_every_gesture(&mut rig);
        assert_eq!(rig.harness.state().state.playback_volume, None);

        // An edit still waiting for its debounce when the headset drops is never replayed.
        let mut rig = headset_rig(DEFAULT_SIZE, daemon_state(), false);
        let slider = volume_slider(&rig);
        move_pointer(&mut rig, slider.center());
        rig.frames(2);
        wheel(&mut rig, 1.0);
        let mut sleeping = daemon_state();
        sleeping.connection = ConnectionState::HeadsetSleeping;
        rig.reply(sleeping, Origin::Poll);
        rig.frames(10);
        rig.reply(daemon_state(), Origin::Poll);
        rig.frames(10);
        assert!(rig.gains_sent().is_empty());
    }

    #[test]
    fn headset_page_keeps_one_center_button_and_drops_the_focus_controls() {
        let mut state = daemon_state();
        state.config.chat_mix = crate::config::ChatMixFocusConfig {
            game_focus: -5,
            chat_focus: 5,
        };
        state.chat_mix_level = Some(131);
        let mut rig = headset_rig(DEFAULT_SIZE, state, false);
        for removed in [
            "Game focus",
            "Chat focus",
            "Customize",
            "Done",
            "Set Game focus to -5",
            "Set Chat focus to +5",
        ] {
            assert!(rig.harness.query_by_label(removed).is_none(), "{removed}");
        }
        let buttons: Vec<String> = rig
            .harness
            .query_all_by_role(Role::Button)
            .chain(rig.harness.query_all_by_role(Role::RadioButton))
            .filter_map(|n| n.label())
            .collect();
        assert!(
            buttons.iter().all(|b| !b.contains("focus")),
            "{buttons:?}"
        );
        assert_eq!(rig.harness.query_all_by_label("Center balance").count(), 1);

        // Volume and balance are the only sliders on the left; the battery gauge only shows.
        let mut sliders: Vec<String> = rig
            .harness
            .query_all_by_role(Role::Slider)
            .filter_map(|n| n.label())
            .collect();
        sliders.sort();
        assert_eq!(
            sliders,
            [
                "Game and chat balance",
                "Headset volume",
                "Microphone gain",
                "Sidetone level"
            ]
        );

        rig.click("Center balance");
        assert_eq!(rig.audio_sent(), [AudioChange::ChatMix { level: 128 }]);
        // Already centered: nothing more to send.
        rig.click("Center balance");
        assert!(rig.audio_sent().is_empty());
    }

    #[test]
    fn headset_page_fits_both_window_sizes_with_and_without_reduced_motion() {
        let mut asleep = daemon_state();
        asleep.connection = ConnectionState::HeadsetSleeping;
        for size in [DEFAULT_SIZE, MIN_SIZE] {
            for reduced_motion in [false, true] {
                for (state, mode) in [(daemon_state(), "live"), (asleep.clone(), "asleep")] {
                    let tag = format!("{size:?} reduced_motion={reduced_motion} {mode}");
                    let rig = headset_rig(size, state, reduced_motion);
                    let mut seen: Vec<(String, Rect)> = Vec::new();
                    for role in [Role::Button, Role::CheckBox, Role::RadioButton, Role::Slider] {
                        for node in rig.harness.query_all_by_role(role) {
                            let name = node.label().unwrap_or_default();
                            let r = to_rect(node.raw_bounds());
                            // Controls stay inside the cards, which end 18 px above the window edge.
                            assert!(
                                r.min.x >= 0.0
                                    && r.min.y >= 0.0
                                    && r.max.x <= size[0]
                                    && r.max.y <= size[1] - 18.0,
                                "{tag}: {name} leaves the page: {r:?}"
                            );
                            seen.push((name, r.shrink(1.0)));
                        }
                    }
                    for (i, (a, ra)) in seen.iter().enumerate() {
                        for (b, rb) in &seen[i + 1..] {
                            assert!(!ra.intersects(*rb), "{tag}: {a} overlaps {b}");
                        }
                    }

                    // The volume slider sits under the volume gauge (right half of the left card)
                    // and above the playback mute row.
                    let slider = volume_slider(&rig);
                    let mute = to_rect(
                        rig.harness
                            .get_by_role_and_label(Role::CheckBox, "Mute playback")
                            .raw_bounds(),
                    );
                    let card_left = 18.0;
                    let card_right = (size[0] - 36.0 - 16.0) * 0.5 + 18.0;
                    let card_mid = (card_left + card_right) * 0.5;
                    assert!(
                        slider.left() > card_mid - 10.0 && slider.right() < card_right,
                        "{tag}: {slider:?}"
                    );
                    assert!(slider.width() >= 120.0, "{tag}: {slider:?}");
                    assert!(slider.bottom() <= mute.top(), "{tag}: {slider:?} vs {mute:?}");
                    let center = to_rect(
                        rig.harness
                            .get_by_role_and_label(Role::Button, "Center balance")
                            .raw_bounds(),
                    );
                    assert!(center.right() < card_right, "{tag}: {center:?}");
                    assert_eq!(
                        rig.harness
                            .get_by_role_and_label(Role::Slider, "Headset volume")
                            .is_disabled(),
                        mode == "asleep",
                        "{tag}"
                    );
                }
            }
        }
    }
}

// ---- WP-C: Flash-write throttle ----

/// One wheel notch over the band labelled `band`, in a single frame.
fn wheel_notch(rig: &mut Rig, band: &str) {
    let pos = to_rect(rig.harness.get_by_label(band).raw_bounds()).center();
    let events = &mut rig.harness.input_mut().events;
    events.push(egui::Event::PointerMoved(pos));
    events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: Vec2::new(0.0, 1.0),
        modifiers: Modifiers::NONE,
    });
    rig.frames(1);
}

/// Commands sent to the daemon since the last call, without the background polls (and the
/// Headset page's Windows sound routing reads, which never reach the daemon).
fn sent_commands(rig: &Rig) -> Vec<WorkerCommand> {
    rig.cmds
        .try_iter()
        .filter(|c| !matches!(c, WorkerCommand::PollState | WorkerCommand::CheckAudioRouting))
        .collect()
}

#[test]
fn a_band_drag_is_written_once_on_release_even_after_long_pauses() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    let band = to_rect(rig.harness.get_by_label("1k Hz").raw_bounds());
    let from = Pos2::new(band.center().x, band.top() + 60.0);
    let to = Pos2::new(band.center().x, band.top() + 180.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(from));
    rig.frames(1);
    rig.harness.input_mut().events.push(button(from, true));
    rig.frames(1);
    let high = rig.config().gains_db[5];
    for i in 1..=4 {
        let p = from + (to - from) * i as f32 / 4.0;
        rig.harness.input_mut().events.push(egui::Event::PointerMoved(p));
        // A second of holding still mid-drag is not a pause that writes.
        rig.frames(30);
        assert!(rig.applied().is_empty(), "nothing is sent while the point is held");
    }
    rig.harness.input_mut().events.push(button(to, false));
    rig.frames(1);
    let low = rig.config().gains_db[5];
    assert!(high > low + 2.0, "the drag lowers the band: {high} -> {low}");
    let sent = rig.applied();
    assert_eq!(sent.len(), 1, "the release sends the curve once");
    assert_eq!(sent[0].gains_db[5], low);
    rig.frames(40);
    assert!(rig.applied().is_empty());
}

#[test]
fn wheel_arrow_key_and_undo_key_edits_are_written_once_after_750_ms_without_a_change() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    assert_eq!(rig.config().gains_db, [0.0; 10]);

    // Four notches 0.4 s apart are one edit; it goes out 0.75 s after the last one.
    let pos = to_rect(rig.harness.get_by_label("250 Hz").raw_bounds()).center();
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    rig.frames(2);
    for _ in 0..4 {
        wheel_notch(&mut rig, "250 Hz");
        rig.frames(11);
        assert!(rig.applied().is_empty());
    }
    assert_eq!(rig.config().gains_db[3], 2.0);
    rig.frames(10); // 0.7 s after the last notch
    assert!(rig.applied().is_empty());
    rig.frames(3); // 0.8 s
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].gains_db[3], 2.0);
    assert_eq!(sent[0].slot_desired_gains(1), Some(sent[0].gains_db));

    // Arrow keys on a focused band follow the same rule.
    rig.harness
        .get_by_role_and_label(Role::Slider, "250 Hz")
        .focus();
    rig.frames(2);
    for _ in 0..3 {
        rig.harness.press_key(Key::ArrowUp);
        rig.frames(10);
        assert!(rig.applied().is_empty());
    }
    assert_eq!(rig.config().gains_db[3], 3.5);
    rig.frames(11); // 0.67 s after the last press
    assert!(rig.applied().is_empty());
    rig.frames(4);
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].gains_db[3], 3.5);

    // So does Ctrl+Z from the keyboard.
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    for pressed in [true, false] {
        let input = rig.harness.input_mut();
        input.modifiers = if pressed { ctrl } else { Modifiers::NONE };
        input.events.push(egui::Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: ctrl,
        });
        rig.frames(1);
    }
    assert_ne!(rig.config().gains_db[3], 3.5, "Ctrl+Z undoes the arrow keys");
    rig.frames(19); // 0.67 s after the undo
    assert!(rig.applied().is_empty());
    rig.frames(4);
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].gains_db, rig.config().gains_db);
}

#[test]
fn a_waiting_curve_edit_reaches_its_own_slot_on_a_slot_switch_or_when_the_window_closes() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    wheel_notch(&mut rig, "32 Hz");
    let edited = rig.config().gains_db;
    assert_eq!(edited[0], 0.5);
    assert!(sent_commands(&rig).is_empty());

    // Picking another slot first writes the edit to Slot 1 only, then selects Slot 2.
    rig.click("Slot 2");
    let cmds = sent_commands(&rig);
    assert!(
        matches!(
            &cmds[..],
            [
                WorkerCommand::WriteSlot {
                    slot: 1,
                    activate: false,
                    gains_db,
                    ..
                },
                WorkerCommand::SelectSlot(2),
            ] if *gains_db == edited
        ),
        "expected a write to Slot 1 and a select of Slot 2"
    );
    rig.frames(30);
    assert!(sent_commands(&rig).is_empty(), "the edit is sent only once");

    // Closing the window sends a waiting edit at once, for the slot it was made on.
    wheel_notch(&mut rig, "32 Hz");
    assert_eq!(rig.config().onboard_slot, 2);
    assert!(rig.applied().is_empty());
    eframe::App::on_exit(rig.harness.state_mut(), None);
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].onboard_slot, 2);
    assert_eq!(sent[0].slot_desired_gains(2), Some(rig.config().gains_db));
    assert_eq!(sent[0].slot_desired_gains(1), Some(edited));

    // With nothing waiting, closing sends nothing.
    eframe::App::on_exit(rig.harness.state_mut(), None);
    assert!(sent_commands(&rig).is_empty());
}

#[test]
fn audio_controls_keep_their_quick_debounce_while_a_curve_edit_settles() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    wheel_notch(&mut rig, "32 Hz");
    rig.click("Headset");
    rig.frames(8);

    let pos = to_rect(
        rig.harness
            .get_by_role_and_label(Role::Slider, "Game and chat balance")
            .raw_bounds(),
    )
    .center();
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    rig.frames(1);
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            modifiers: Modifiers::NONE,
        });
    rig.frames(5);
    // The mix goes out after 0.11 s; the curve edit made earlier is still settling.
    let cmds = sent_commands(&rig);
    assert!(
        matches!(
            &cmds[..],
            [WorkerCommand::SetAudio(AudioChange::ChatMix { level: 129 })]
        ),
        "only the Game/Chat mix is sent so far"
    );
    rig.frames(10);
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].gains_db[0], 0.5);
}

// ---- WP-A: EQ headroom and presets ----

use super::equalizer::Headroom;

const LOWERED_CLEAN_V: &str = "\u{2212}7.5 dB applied; raise the volume";
const TURN_ON_FIX: &str = "May clip: turn on Prevent clipping";
const LOWER_NOW_FIX: &str = "May clip: lower this slot now";

fn headroom(rig: &Rig) -> Headroom {
    rig.harness.state().headroom()
}

/// Slot 2 is active and the headset still holds its raw FPS Footsteps curve (peak +4.5 dB),
/// as after adopting it from the headset or restoring the backup.
fn slot2_unlowered() -> DaemonState {
    let mut state = daemon_state();
    state.config.select_active_slot(2, None);
    state.onboard_profiles.as_mut().unwrap().confirmed_active_slot = Some(2);
    state
}

fn rig_with_motion(size: [f32; 2], state: DaemonState, reduced_motion: bool) -> Rig {
    let (cmd_tx, cmds) = mpsc::channel();
    let (events, evt_rx) = mpsc::channel();
    let harness = Harness::builder()
        .with_size(Vec2::from(size))
        .with_step_dt(1.0 / 30.0)
        .build_eframe(move |cc| {
            StudioApp::new(&cc.egui_ctx, state, cmd_tx, evt_rx, reduced_motion)
        });
    let mut rig = Rig {
        harness,
        cmds,
        events,
    };
    rig.frames(45);
    rig.applied();
    rig
}

#[test]
fn the_equalizer_drops_gain_wheel_lock_center_and_smooth_and_the_tray_drops_the_lock() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    for gone in [
        "Headset gain",
        "Follow station wheel",
        "Center",
        "Smooth",
        "Alpha 2 Bass Slam",
        "Harman Reference",
    ] {
        assert!(
            rig.harness.query_by_label(gone).is_none(),
            "{gone} is still on the Equalizer page"
        );
    }
    assert!(rig.harness.query_by_label("Reset to flat").is_some());
    assert!(rig.harness.query_by_label("Balanced").is_some());
    assert!(
        rig.harness
            .query_by_role_and_label(Role::CheckBox, "Prevent clipping")
            .is_some()
    );
    // The tray menu is built inline with Win32 calls, so its source is checked instead.
    for tray in [
        include_str!("../tray.rs"),
        include_str!("../tray/auto_slots.rs"),
        include_str!("../tray/hotkeys.rs"),
        include_str!("../tray/icon.rs"),
        include_str!("../tray/menu.rs"),
        include_str!("../tray/monitor.rs"),
        include_str!("../tray/monitor/events.rs"),
        include_str!("../tray/monitor/pass.rs"),
        include_str!("../tray/requests.rs"),
        include_str!("../tray/state.rs"),
        include_str!("../tray/window.rs"),
    ] {
        assert!(!tray.contains("Follow station wheel"));
        assert!(!tray.contains("IDM_LOCK_PROFILE"));
    }

    // Scrolling on the curve edits a band and never the headset volume.
    let pos = to_rect(rig.harness.get_by_label("32 Hz").raw_bounds()).center();
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    rig.frames(2);
    rig.harness
        .input_mut()
        .events
        .push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            modifiers: Modifiers::NONE,
        });
    rig.frames(10);
    assert_eq!(rig.config().gains_db[0], 0.5);
    assert!(rig.gains_sent().is_empty());
}

#[test]
fn prevent_clipping_shows_the_applied_shift_and_may_clip_turns_it_on_in_one_click() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    assert!(rig.config().prevent_clipping);
    assert_eq!(headroom(&rig), Headroom::Clear);
    assert_eq!(
        rig.harness
            .get_by_role_and_label(Role::CheckBox, "Prevent clipping")
            .toggled(),
        Some(Toggled::True)
    );

    // The editor and the saved curve keep the preset's shape; the shift is shown next to it.
    rig.click("Alpha 2 Clean V");
    let sent = rig.applied().pop().unwrap();
    assert_eq!(sent.gains_db, builtin_gains("Alpha 2 Clean V"));
    assert!(sent.prevent_clipping);
    assert_eq!(headroom(&rig), Headroom::Lowered(7.5));
    assert!(rig.harness.query_by_label(LOWERED_CLEAN_V).is_some());
    assert_eq!(rig.harness.query_all_by_label_contains("May clip").count(), 0);

    // Off: the boost may clip, and the badge turns protection back on in one click.
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Prevent clipping")
        .click();
    rig.frames(3);
    assert!(!rig.applied().pop().unwrap().prevent_clipping);
    assert_eq!(headroom(&rig), Headroom::MayClip { apply_now: false });
    assert!(rig.harness.query_by_label(LOWERED_CLEAN_V).is_none());
    rig.click(TURN_ON_FIX);
    assert!(rig.applied().pop().unwrap().prevent_clipping);
    assert!(rig.harness.query_by_label(TURN_ON_FIX).is_none());
    assert!(rig.harness.query_by_label(LOWERED_CLEAN_V).is_some());

    // With EQ off the headset plays flat, so there is nothing to warn about.
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Prevent clipping")
        .click();
    rig.frames(3);
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Equalizer")
        .click();
    rig.frames(3);
    assert!(!rig.config().enabled);
    assert_eq!(headroom(&rig), Headroom::Clear);
    assert_eq!(rig.harness.query_all_by_label_contains("May clip").count(), 0);

    // A curve that never goes above 0 dB needs no shift.
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Prevent clipping")
        .click();
    rig.frames(3);
    rig.click("Reset to flat");
    assert!(rig.config().enabled);
    assert_eq!(headroom(&rig), Headroom::Clear);
    assert_eq!(rig.harness.query_all_by_label_contains("dB applied").count(), 0);
}

#[test]
fn a_slot_still_holding_a_boosted_curve_is_lowered_in_one_click() {
    use crate::config::with_headroom;
    let fps = builtin_gains("FPS Footsteps");
    let state = slot2_unlowered();
    let mut rig = Rig::new(DEFAULT_SIZE, state.clone());
    assert_eq!(headroom(&rig), Headroom::MayClip { apply_now: true });
    let _: Vec<_> = rig.cmds.try_iter().collect();

    // One write of the stored curve to this slot only; the write lowers it.
    rig.click(LOWER_NOW_FIX);
    let cmds: Vec<_> = rig
        .cmds
        .try_iter()
        .filter(|c| !matches!(c, WorkerCommand::PollState))
        .collect();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(
        &cmds[0],
        WorkerCommand::WriteSlot {
            slot: 2,
            gains_db,
            activate: false,
            force: false,
            ..
        } if *gains_db == fps
    ));
    // The write is on its way, so the stored curve counts and the warning goes away.
    assert_eq!(headroom(&rig), Headroom::Lowered(4.5));

    let mut written = state.clone();
    written.onboard_profiles.as_mut().unwrap().slots[1].hardware_gains_db =
        Some(with_headroom(&fps));
    rig.reply(written.clone(), Origin::Profile);
    assert_eq!(headroom(&rig), Headroom::Lowered(4.5));
    assert!(
        rig.harness
            .query_by_label("\u{2212}4.5 dB applied; raise the volume")
            .is_some()
    );

    // A reply that still shows the old curve while the daemon is busy does not flash the warning.
    let mut busy = state.clone();
    busy.syncing = true;
    rig.reply(busy, Origin::Poll);
    assert_eq!(headroom(&rig), Headroom::Lowered(4.5));

    // Offline nothing can be written, so nothing is offered.
    let mut asleep = state;
    asleep.connection = ConnectionState::HeadsetSleeping;
    rig.reply(asleep, Origin::Poll);
    assert_eq!(headroom(&rig), Headroom::Lowered(4.5));
    assert!(rig.harness.query_by_label(LOWER_NOW_FIX).is_none());
}

/// Every headroom state fits next to Reset to flat at both window sizes, without overlaps.
#[test]
fn headroom_states_fit_the_default_and_smallest_windows() {
    let mut lowered = daemon_state();
    lowered
        .config
        .set_slot_curve(1, "Alpha 2 Clean V", builtin_gains("Alpha 2 Clean V"));
    let mut may_clip = lowered.clone();
    may_clip.config.prevent_clipping = false;
    let cases = [
        (lowered, Headroom::Lowered(7.5), LOWERED_CLEAN_V),
        (may_clip, Headroom::MayClip { apply_now: false }, TURN_ON_FIX),
        (slot2_unlowered(), Headroom::MayClip { apply_now: true }, LOWER_NOW_FIX),
    ];
    for (size, reduced_motion) in [(DEFAULT_SIZE, false), (MIN_SIZE, false), (MIN_SIZE, true)] {
        for (state, expected, label) in &cases {
            let rig = rig_with_motion(size, state.clone(), reduced_motion);
            let tag = format!("{size:?} reduced_motion={reduced_motion} {label}");
            assert_eq!(headroom(&rig), *expected, "{tag}");
            // Found by its full text, so it is not cut off.
            let shown = to_rect(rig.harness.get_by_label(label).raw_bounds());
            let reset = to_rect(rig.harness.get_by_label("Reset to flat").raw_bounds());
            assert!(shown.right() < reset.left(), "{tag}: runs into Reset to flat");

            let mut seen: Vec<(String, Rect)> = Vec::new();
            for role in [Role::Button, Role::CheckBox, Role::RadioButton, Role::Slider] {
                for node in rig.harness.query_all_by_role(role) {
                    let name = node.label().unwrap_or_default();
                    // Rows further down the preset list are reached by scrolling.
                    if BUILTIN_PRESETS.iter().any(|p| p.name == name)
                        || name == "Late night"
                        || name.starts_with("Delete ")
                        || name.starts_with("Restore original")
                    {
                        continue;
                    }
                    let r = to_rect(node.raw_bounds());
                    assert!(
                        r.min.x >= 0.0 && r.min.y >= 0.0 && r.max.x <= size[0] && r.max.y <= size[1],
                        "{tag}: {name} leaves the window: {r:?}"
                    );
                    seen.push((name, r.shrink(1.0)));
                }
            }
            for (i, (a, ra)) in seen.iter().enumerate() {
                for (b, rb) in &seen[i + 1..] {
                    assert!(!ra.intersects(*rb), "{tag}: {a} overlaps {b}");
                }
            }
        }
    }
}

// ---- WP-E: Station alerts and defaults ----

fn open_alerts(rig: &mut Rig) {
    rig.click("Station");
    rig.frames(10);
    rig.click("Alerts");
    rig.frames(5);
}

fn alert_shown(rig: &Rig, label: &str) -> bool {
    rig.harness
        .query_by_role_and_label(Role::CheckBox, label)
        .is_some()
}

#[test]
fn the_alerts_tab_shows_four_alerts_and_folds_the_rest_under_more_alerts() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    open_alerts(&mut rig);
    let (visible, folded) = INDICATOR_CUES.split_at(4);
    assert_eq!(
        visible,
        ["Volume changes", "Mic is muted", "Battery is low", "Headset disconnects"]
    );
    assert!(visible.iter().all(|cue| alert_shown(&rig, cue)));
    assert!(folded.iter().all(|cue| !alert_shown(&rig, cue)));
    // Showing the battery is a tray and shortcut action, not an alert.
    assert!(!alert_shown(&rig, "You check the battery"));

    rig.click("More alerts");
    assert!(INDICATOR_CUES.iter().all(|cue| alert_shown(&rig, cue)));
    assert!(!alert_shown(&rig, "You check the battery"));
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Charging finishes")
        .click();
    rig.frames(3);
    assert!(rig.applied().pop().unwrap().lighting.indicators.charging_complete);

    // Folding them away again keeps their switches.
    rig.click("More alerts");
    assert!(folded.iter().all(|cue| !alert_shown(&rig, cue)));
    assert!(rig.config().lighting.indicators.charging_complete);
}

#[test]
fn status_keys_start_on_auto_and_a_picked_key_wins() {
    use crate::config::StatusKeyChoice;
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    open_alerts(&mut rig);
    let ind = rig.config().lighting.indicators;
    assert_eq!(ind.mic_mute_key_choice(), StatusKeyChoice::Auto);
    assert_eq!(ind.sidetone_key_choice(), StatusKeyChoice::Auto);

    // Picking 1.1.0's default key is now a real choice that reaches the daemon.
    rig.click("Mic mute indicator on Key 4");
    assert_eq!(
        rig.config().lighting.indicators.mic_mute_key_choice(),
        StatusKeyChoice::Key(4)
    );
    let sent = rig.applied().pop().unwrap().lighting.indicators;
    assert_eq!(sent.mic_mute_key_choice(), StatusKeyChoice::Key(4));

    // Auto hands the light back to the station's key actions.
    rig.click("Mic mute indicator: Auto");
    assert_eq!(
        rig.config().lighting.indicators.mic_mute_key_choice(),
        StatusKeyChoice::Auto
    );
    rig.click("Sidetone indicator on Key 6");
    assert_eq!(
        rig.config().lighting.indicators.sidetone_key_choice(),
        StatusKeyChoice::Key(6)
    );
}

#[test]
fn the_first_switch_into_stealth_with_every_alert_off_turns_on_the_recommended_set_once() {
    use crate::config::StationLightingMode;
    const TOAST: &str = "Turned on the recommended Stealth alerts";
    // A 1.1.0 user: every alert off.
    let mut state = daemon_state();
    let ind = &mut state.config.lighting.indicators;
    ind.mic_mute = false;
    ind.low_battery = false;
    ind.rf_disconnect = false;
    let mut rig = Rig::new(DEFAULT_SIZE, state);
    open_alerts(&mut rig);

    rig.click("Stealth");
    let lights = rig.config().lighting.clone();
    assert_eq!(lights.mode(), StationLightingMode::Stealth);
    let ind = lights.indicators;
    assert!(lights.volume_display && ind.mic_mute && ind.low_battery && ind.rf_disconnect);
    assert!(!ind.sidetone && !ind.chat_mix && !ind.profile_switch && !ind.charging_complete);
    assert!(rig.harness.query_by_label(TOAST).is_some());
    assert_eq!(rig.applied().pop().unwrap().lighting, lights);

    // The user turns them off again; coming back into Stealth leaves them off, without a toast.
    for cue in &INDICATOR_CUES[..4] {
        rig.harness.get_by_role_and_label(Role::CheckBox, cue).click();
        rig.frames(2);
    }
    rig.click("On");
    rig.frames(90);
    assert!(rig.harness.query_by_label(TOAST).is_none());
    rig.click("Stealth");
    let lights = &rig.config().lighting;
    assert_eq!(lights.mode(), StationLightingMode::Stealth);
    let ind = lights.indicators;
    assert!(!lights.volume_display && !ind.mic_mute && !ind.low_battery && !ind.rf_disconnect);
    assert!(rig.harness.query_by_label(TOAST).is_none());
}

/// The Alerts tab stays inside the inspector at both window sizes, with More alerts closed and
/// open; closed, everything fits without scrolling.
#[test]
fn the_alerts_tab_fits_both_window_sizes_with_more_alerts_closed_and_open() {
    for (size, reduced_motion) in [(DEFAULT_SIZE, false), (MIN_SIZE, false), (MIN_SIZE, true)] {
        let mut rig = rig_with_motion(size, daemon_state(), reduced_motion);
        open_alerts(&mut rig);
        // The inspector is as wide as its tab strip, whose tabs sit 4 px inside it.
        let tab = |label: &str| to_rect(rig.harness.get_by_label(label).raw_bounds());
        let inspector_x = tab("Light").left() - 4.0..=tab("Alerts").right() + 4.0;
        for open in [false, true] {
            let tag = format!("{size:?} reduced_motion={reduced_motion} open={open}");
            if open {
                rig.click("More alerts");
                rig.frames(10);
            }
            let mut seen: Vec<(String, Rect)> = Vec::new();
            for role in [Role::Button, Role::CheckBox] {
                for node in rig.harness.query_all_by_role(role) {
                    let name = node.label().unwrap_or_default();
                    if !in_indicator_list(&name) && name != "More alerts" {
                        continue;
                    }
                    let r = to_rect(node.raw_bounds());
                    assert!(
                        inspector_x.contains(&r.left()) && inspector_x.contains(&r.right()),
                        "{tag}: {name} leaves the inspector: {r:?}"
                    );
                    if !open {
                        assert!(r.bottom() <= size[1], "{tag}: {name} is cut off: {r:?}");
                    }
                    seen.push((name, r.shrink(1.0)));
                }
            }
            // Each alert with its preview, More alerts, Keep them lit and 2 x 7 key chips.
            let alerts = if open { 8 } else { 4 };
            assert_eq!(seen.len(), alerts * 2 + 2 + 14, "{tag}");
            for (i, (a, ra)) in seen.iter().enumerate() {
                for (b, rb) in &seen[i + 1..] {
                    assert!(!ra.intersects(*rb), "{tag}: {a} overlaps {b}");
                }
            }
        }
    }
}

// ---- WP-F: Battery and tray ----

const TROUBLESHOOTING: [&str; 4] = [
    "Restart base station",
    "Re-apply EQ now",
    "Open settings folder",
    "Open log file",
];

fn open_page(rig: &mut Rig, page: &str) {
    rig.harness.get_by_role_and_label(Role::Button, page).click();
    rig.frames(15);
    let _: Vec<_> = rig.cmds.try_iter().collect();
}

#[test]
fn settings_troubleshooting_reapplies_the_eq_and_opens_the_settings_folder_and_the_log() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    open_page(&mut rig, "Settings");
    assert!(rig.harness.query_by_label("Troubleshooting").is_some());

    // Re-apply writes the active slot again: one forced apply of the current config, like
    // `--force-apply`, and no ordinary apply next to it.
    rig.click("Re-apply EQ now");
    let sent = sent_commands(&rig);
    assert_eq!(sent.len(), 1);
    assert!(matches!(&sent[0], WorkerCommand::ReapplyConfig(c) if **c == *rig.config()));

    let opened = |rig: &mut Rig, label: &str| -> Vec<String> {
        rig.click(label);
        sent_commands(rig)
            .into_iter()
            .map(|c| match c {
                WorkerCommand::OpenUrl(target) => target,
                _ => panic!("{label} sent something other than a path to open"),
            })
            .collect()
    };
    let folder = Config::config_dir().to_string_lossy().into_owned();
    let log = crate::log::log_path().to_string_lossy().into_owned();
    assert_eq!(opened(&mut rig, "Open settings folder"), std::slice::from_ref(&folder));
    assert_eq!(opened(&mut rig, "Open log file"), std::slice::from_ref(&log));

    // With the headset asleep there is nothing to write to; the files still open.
    let mut asleep = daemon_state();
    asleep.connection = ConnectionState::HeadsetSleeping;
    let mut rig = Rig::new(DEFAULT_SIZE, asleep);
    open_page(&mut rig, "Settings");
    let reapply = rig.harness.get_by_role_and_label(Role::Button, "Re-apply EQ now");
    assert!(reapply.is_disabled());
    reapply.click();
    rig.frames(3);
    assert!(sent_commands(&rig).is_empty());
    assert_eq!(opened(&mut rig, "Open settings folder"), [folder]);
    assert_eq!(opened(&mut rig, "Open log file"), [log]);
}

#[test]
fn the_low_battery_notification_switch_is_on_by_default_and_saves_when_flipped() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    open_page(&mut rig, "Settings");
    let switch = || {
        rig.harness
            .get_by_role_and_label(Role::CheckBox, "Low battery notification")
            .toggled()
    };
    assert_eq!(switch(), Some(Toggled::True));
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Low battery notification")
        .click();
    rig.frames(3);
    assert!(!rig.config().low_battery_notification);
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].low_battery_notification);
    assert_eq!(
        rig.harness
            .get_by_role_and_label(Role::CheckBox, "Low battery notification")
            .toggled(),
        Some(Toggled::False)
    );
}

/// The left Settings card holds App and Troubleshooting above the device details and About, at
/// both window sizes, live or with the asleep notice taking space.
#[test]
fn settings_fits_both_window_sizes_with_the_troubleshooting_section() {
    let mut asleep = daemon_state();
    asleep.connection = ConnectionState::HeadsetSleeping;
    for (size, reduced_motion) in [(DEFAULT_SIZE, false), (MIN_SIZE, false), (MIN_SIZE, true)] {
        for (state, mode) in [(daemon_state(), "live"), (asleep.clone(), "asleep")] {
            let tag = format!("{size:?} reduced_motion={reduced_motion} {mode}");
            let mut rig = rig_with_motion(size, state, reduced_motion);
            open_page(&mut rig, "Settings");
            rig.frames(60);
            let card_right = (size[0] - 36.0 - 16.0) * 0.5 + 18.0;
            // The header and the asleep notice sit above the cards.
            let card_top = to_rect(rig.harness.get_by_label("App").raw_bounds()).top();
            let mut seen: Vec<(String, Rect)> = Vec::new();
            for role in [Role::Button, Role::CheckBox, Role::Label, Role::TextInput] {
                for node in rig.harness.query_all_by_role(role) {
                    let name = node.label().or(node.value()).unwrap_or_default();
                    let r = to_rect(node.raw_bounds());
                    // The left card only.
                    if r.left() >= card_right || r.top() < card_top {
                        continue;
                    }
                    assert!(
                        r.right() <= card_right && r.bottom() <= size[1] - 18.0,
                        "{tag}: {name} leaves the card: {r:?}"
                    );
                    seen.push((name, r.shrink(1.0)));
                }
            }
            let names: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
            for expected in TROUBLESHOOTING
                .into_iter()
                .chain(["Start with Windows", "Low battery notification", "Release notes"])
            {
                assert!(names.contains(&expected), "{tag}: {expected} missing in {names:?}");
            }
            for (i, (a, ra)) in seen.iter().enumerate() {
                for (b, rb) in &seen[i + 1..] {
                    assert!(!ra.intersects(*rb), "{tag}: {a} {ra:?} overlaps {b} {rb:?}");
                }
            }
        }
    }
}

#[test]
fn the_headset_page_shows_the_time_left_under_the_battery_gauge() {
    const LEFT: &str = "About 12 h left";
    let mut state = daemon_state();
    state.battery_minutes_left = Some(12 * 60 + 5);
    for (size, reduced_motion) in [(DEFAULT_SIZE, false), (MIN_SIZE, false), (MIN_SIZE, true)] {
        let tag = format!("{size:?} reduced_motion={reduced_motion}");
        let mut rig = rig_with_motion(size, state.clone(), reduced_motion);
        open_page(&mut rig, "Headset");
        let left = to_rect(rig.harness.get_by_label(LEFT).raw_bounds());
        let slider = to_rect(
            rig.harness
                .get_by_role_and_label(Role::Slider, "Headset volume")
                .raw_bounds(),
        );
        let mute = to_rect(
            rig.harness
                .get_by_role_and_label(Role::CheckBox, "Mute playback")
                .raw_bounds(),
        );
        // Under the battery gauge in the left half of the card, level with the volume slider.
        let card_mid = (18.0 + (size[0] - 36.0 - 16.0) * 0.5 + 18.0) * 0.5;
        assert!(left.left() >= 18.0 && left.right() < card_mid, "{tag}: {left:?}");
        assert!((left.center().y - slider.center().y).abs() < 1.0, "{tag}");
        assert!(!left.intersects(slider) && left.bottom() <= mute.top(), "{tag}: {left:?}");
    }

    // Only while the headset is connected and discharging, and once there is an estimate.
    let mut charging = state.clone();
    charging.battery = Some(BatteryInfoDto {
        charging: true,
        percent: 64,
    });
    let mut asleep = state.clone();
    asleep.connection = ConnectionState::HeadsetSleeping;
    let mut unknown = state.clone();
    unknown.battery_minutes_left = None;
    for (state, mode) in [(charging, "charging"), (asleep, "asleep"), (unknown, "no estimate")] {
        let mut rig = Rig::new(DEFAULT_SIZE, state);
        open_page(&mut rig, "Headset");
        assert!(rig.harness.query_by_label_contains("left").is_none(), "{mode}");
    }
}

// ---- WP-G: Preset sharing ----

/// `src/testdata/ngenuity-preferences.json`: Footsteps+, Movie Night and Flat Out can be
/// imported; a 5-band preset, an unnamed one and a second "movie night" are left out.
fn ngenuity_fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/ngenuity-preferences.json")
}

/// The file dialog the window asked for closes with `outcome`.
fn preset_file_closes(rig: &mut Rig, outcome: preset_files::PresetFileOutcome) {
    rig.events.send(WorkerEvent::PresetFile(outcome)).unwrap();
    rig.frames(3);
}

#[test]
fn importing_a_preset_file_adds_a_user_preset_plays_it_once_and_undoes_in_one_step() {
    use preset_files::PresetFileOutcome;
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    let before = rig.config().clone();
    rig.click("Import preset");
    assert!(matches!(sent_commands(&rig).as_slice(), [WorkerCommand::ImportPresetFile]));
    // One dialog at a time.
    for action in ["Import preset", "Export preset"] {
        assert!(rig.harness.get_by_label(action).is_disabled(), "{action}");
    }
    rig.click("Import preset");
    assert!(sent_commands(&rig).is_empty());

    // The file is named like a preset the user has: the import goes next to it, not over it.
    let boosted = [4.0, 3.0, 1.0, 0.0, -1.0, 0.0, 1.0, 2.0, 3.0, 6.5];
    preset_file_closes(
        &mut rig,
        PresetFileOutcome::Imported(ImportedPreset {
            name: "Late night".to_owned(),
            gains_db: boosted,
        }),
    );
    let cfg = rig.config().clone();
    assert_eq!(cfg.preset_name, "Late night 2");
    assert_eq!(cfg.gains_db, boosted);
    assert_eq!(cfg.slot_desired_gains(1), Some(boosted));
    assert_eq!(cfg.saved_gains_for_preset("Late night 2"), Some(boosted));
    assert_eq!(
        cfg.saved_gains_for_preset("Late night"),
        before.saved_gains_for_preset("Late night")
    );
    assert!(!cfg.is_current_preset_modified());
    assert!(rig.harness.query_by_label("Imported Late night 2").is_some());
    assert!(
        rig.harness
            .query_by_role_and_label(Role::Button, "Late night 2")
            .is_some()
    );
    assert!(!rig.harness.get_by_label("Import preset").is_disabled());

    // Sent once, as drawn: Prevent clipping lowers it only on its way into the slot.
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].gains_db, boosted);
    assert_eq!(sent[0].custom_presets, cfg.custom_presets);
    assert!(sent[0].prevent_clipping);
    assert_eq!(headroom(&rig), Headroom::Lowered(6.5));

    // One undo takes the preset away and brings the previous curve back.
    rig.click("Undo (Ctrl+Z)");
    assert_eq!(rig.config().custom_presets, before.custom_presets);
    assert_eq!(rig.config().preset_name, before.preset_name);
    assert_eq!(rig.config().gains_db, before.gains_db);
    assert_eq!(rig.applied().pop().unwrap().gains_db, before.gains_db);
}

#[test]
fn exporting_sends_the_curve_on_screen_and_failed_or_cancelled_dialogs_change_nothing() {
    use preset_files::PresetFileOutcome;
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Late night");
    let late_night = rig.config().gains_db;
    let _ = sent_commands(&rig);
    rig.click("Export preset");
    let sent = sent_commands(&rig);
    assert_eq!(sent.len(), 1);
    assert!(matches!(
        &sent[0],
        WorkerCommand::ExportPresetFile { name, gains_db }
            if name == "Late night" && *gains_db == late_night
    ));
    assert!(rig.harness.get_by_label("Import preset").is_disabled());
    preset_file_closes(
        &mut rig,
        PresetFileOutcome::Exported("Late night.hxeq.json".to_owned()),
    );
    assert!(rig.harness.query_by_label("Exported Late night.hxeq.json").is_some());

    let cfg = rig.config().clone();
    for outcome in [
        PresetFileOutcome::Failed("This file is too large to be a preset".to_owned()),
        PresetFileOutcome::Cancelled,
    ] {
        rig.click("Import preset");
        assert_eq!(sent_commands(&rig).len(), 1);
        preset_file_closes(&mut rig, outcome);
        assert_eq!(*rig.config(), cfg);
        assert!(rig.applied().is_empty());
        assert!(!rig.harness.get_by_label("Import preset").is_disabled());
    }
    assert!(
        rig.harness
            .query_by_label("This file is too large to be a preset")
            .is_some()
    );
}

#[test]
fn the_ngenuity_picker_lists_presets_from_preferences_json_and_imports_the_picked_one() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.harness.state_mut().ngenuity_path = ngenuity_fixture();
    open_page(&mut rig, "Settings");
    assert!(rig.harness.query_by_label("NGENUITY preset name").is_none(), "no free text");
    assert!(
        rig.harness
            .get_by_role_and_label(Role::Button, "Import from NGENUITY")
            .is_disabled()
    );

    rig.harness
        .get_by_role_and_label(Role::ComboBox, "NGENUITY preset")
        .click();
    rig.frames(3);
    // Each entry is a named choice for screen readers.
    for listed in ["Footsteps+", "Movie Night", "Flat Out"] {
        assert!(
            rig.harness
                .query_by_role_and_label(Role::Button, listed)
                .is_some(),
            "{listed}"
        );
    }
    for left_out in ["Five Band", "movie night"] {
        assert!(rig.harness.query_by_label(left_out).is_none(), "{left_out}");
    }
    rig.click("Movie Night");
    assert!(rig.harness.query_by_label("Footsteps+").is_none(), "the list closes");

    rig.click("Import from NGENUITY");
    let sent = sent_commands(&rig);
    assert_eq!(sent.len(), 1);
    assert!(matches!(&sent[0], WorkerCommand::ImportNgenuity(name) if name == "Movie Night"));
    let unnamed = unnamed_controls(&rig, "Settings");
    assert!(unnamed.is_empty(), "{unnamed:?}");

    // Without NGENUITY there is nothing to pick, and the row says why.
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    open_page(&mut rig, "Settings");
    assert!(rig.harness.query_by_label("NGENUITY is not installed").is_some());
    assert_eq!(rig.harness.query_all_by_role(Role::ComboBox).count(), 0);
    assert!(rig.harness.query_by_label("Import from NGENUITY").is_none());

    // Installed later: its presets show up the next time Settings opens.
    rig.harness.state_mut().ngenuity_path = ngenuity_fixture();
    open_page(&mut rig, "Equalizer");
    open_page(&mut rig, "Settings");
    assert!(
        rig.harness
            .query_by_role_and_label(Role::ComboBox, "NGENUITY preset")
            .is_some()
    );
    assert!(rig.harness.query_by_label("NGENUITY is not installed").is_none());
}

/// Import and Export sit in the presets card's heading row; the NGENUITY picker is no taller than
/// the row it replaced and the Settings card still fits, live or with the asleep notice.
#[test]
fn preset_sharing_controls_fit_both_window_sizes() {
    let mut asleep = daemon_state();
    asleep.connection = ConnectionState::HeadsetSleeping;
    for (size, reduced_motion) in [(DEFAULT_SIZE, false), (MIN_SIZE, false), (MIN_SIZE, true)] {
        for (state, mode) in [(daemon_state(), "live"), (asleep.clone(), "asleep")] {
            let tag = format!("{size:?} reduced_motion={reduced_motion} {mode}");
            let mut rig = rig_with_motion(size, state, reduced_motion);
            let rect = |rig: &Rig, role: Role, label: &str| {
                to_rect(rig.harness.get_by_role_and_label(role, label).raw_bounds())
            };

            // Equalizer: left card is 264 px wide at x = 18, with 18 px padding.
            let import = rect(&rig, Role::Button, "Import preset");
            let export = rect(&rig, Role::Button, "Export preset");
            let heading = rect(&rig, Role::Label, "Presets");
            let first_row = rect(&rig, Role::Button, "Alpha 2 Clean V");
            assert!(heading.right() < import.left(), "{tag}: heading {heading:?}");
            assert!(import.right() < export.left(), "{tag}");
            assert!(import.left() >= 36.0 && export.right() <= 18.0 + 264.0 - 18.0 + 0.5, "{tag}");
            assert!(import.bottom().max(export.bottom()) < first_row.top(), "{tag}");

            // Settings: the picker row is as tall as the "not installed" row before it.
            open_page(&mut rig, "Settings");
            rig.frames(60);
            let troubleshooting_empty = rect(&rig, Role::Label, "Troubleshooting").top();
            rig.harness.state_mut().ngenuity_path = ngenuity_fixture();
            open_page(&mut rig, "Equalizer");
            open_page(&mut rig, "Settings");
            rig.frames(60);
            let troubleshooting = rect(&rig, Role::Label, "Troubleshooting").top();
            assert!((troubleshooting - troubleshooting_empty).abs() < 0.5, "{tag}");

            let card_right = (size[0] - 36.0 - 16.0) * 0.5 + 18.0;
            let card_top = rect(&rig, Role::Label, "App").top();
            let mut seen: Vec<(String, Rect)> = Vec::new();
            for role in [Role::Button, Role::CheckBox, Role::Label, Role::ComboBox] {
                for node in rig.harness.query_all_by_role(role) {
                    let name = node.label().or(node.value()).unwrap_or_default();
                    let r = to_rect(node.raw_bounds());
                    if r.left() >= card_right || r.top() < card_top {
                        continue;
                    }
                    assert!(
                        r.right() <= card_right && r.bottom() <= size[1] - 18.0,
                        "{tag}: {name} leaves the card: {r:?}"
                    );
                    seen.push((name, r.shrink(1.0)));
                }
            }
            let names: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
            for expected in ["NGENUITY preset", "Import from NGENUITY", "Open log file", "Release notes"] {
                assert!(names.contains(&expected), "{tag}: {expected} missing in {names:?}");
            }
            for (i, (a, ra)) in seen.iter().enumerate() {
                for (b, rb) in &seen[i + 1..] {
                    assert!(!ra.intersects(*rb), "{tag}: {a} {ra:?} overlaps {b} {rb:?}");
                }
            }
        }
    }
}

#[test]
fn a_1_1_0_config_still_on_harman_reference_shows_balanced_without_unsaved_changes() {
    let mut state = daemon_state();
    state.config =
        Config::from_toml_str(include_str!("../testdata/config-1.1.0-customized.toml")).unwrap();
    let rig = Rig::new(DEFAULT_SIZE, state);
    assert_eq!(rig.config().preset_name, "Balanced");
    assert_eq!(
        rig.harness
            .get_by_role_and_label(Role::Button, "Balanced")
            .toggled(),
        Some(Toggled::True)
    );
    for edited in ["Save", "Discard"] {
        assert!(rig.harness.query_by_label(edited).is_none(), "{edited} is offered");
    }
}

// ---- WP-H: Audio routing check ----

/// Click a page tab without draining the commands it causes.
fn switch_page(rig: &mut Rig, page: &str) {
    rig.harness.get_by_role_and_label(Role::Button, page).click();
    rig.frames(3);
}

/// How many times the window asked to read Windows sound routing since the last call.
fn routing_checks(rig: &Rig) -> usize {
    rig.cmds
        .try_iter()
        .filter(|c| matches!(c, WorkerCommand::CheckAudioRouting))
        .count()
}

/// The routing read the window asked for answers with `routing`.
fn routing_answers(rig: &mut Rig, routing: crate::audio_routing::Routing) {
    rig.events.send(WorkerEvent::AudioRouting(routing)).unwrap();
    rig.frames(2);
}

fn set_minimized(rig: &mut Rig, minimized: bool) {
    rig.harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .minimized = Some(minimized);
}

#[test]
fn windows_sound_routing_is_read_only_while_the_headset_page_is_on_screen() {
    use crate::audio_routing::Routing;
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    // Ten seconds on the Equalizer page: nothing is read.
    rig.frames(300);
    assert_eq!(routing_checks(&rig), 0);

    // Opening the Headset page reads at once, and not again while that read is out.
    switch_page(&mut rig, "Headset");
    assert_eq!(routing_checks(&rig), 1);
    rig.frames(150);
    assert_eq!(routing_checks(&rig), 0);

    // Then again 3 seconds after each answer, not sooner.
    routing_answers(&mut rig, Routing::Ok);
    rig.frames(80);
    assert_eq!(routing_checks(&rig), 0);
    rig.frames(15);
    assert_eq!(routing_checks(&rig), 1);
    routing_answers(&mut rig, Routing::Ok);

    // A minimized window shows nothing, so it reads nothing.
    set_minimized(&mut rig, true);
    rig.frames(300);
    assert_eq!(routing_checks(&rig), 0);
    set_minimized(&mut rig, false);
    rig.frames(2);
    assert_eq!(routing_checks(&rig), 1);
    routing_answers(&mut rig, Routing::Ok);

    // No other page reads either.
    for page in ["Equalizer", "Station", "Settings"] {
        switch_page(&mut rig, page);
        rig.frames(150);
        assert_eq!(routing_checks(&rig), 0, "{page}");
    }
}

#[test]
fn the_routing_row_says_what_windows_does_and_opens_sound_settings() {
    use crate::audio_routing::Routing;
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    switch_page(&mut rig, "Headset");
    assert!(
        rig.harness
            .query_by_label("Checking Windows sound. Looking for Game and Chat")
            .is_some()
    );
    let named = |name: &str| Some(name.to_owned());
    for (routing, said) in [
        (
            Routing::Ok,
            "Game and Chat are set up. Sound plays on Game, calls on Chat",
        ),
        (
            Routing::ChatUnused {
                communications: named("Speakers (USB Audio Device)"),
            },
            "Chat is unused. Calls go to Speakers (USB Audio Device)",
        ),
        (
            Routing::ChatUnused {
                communications: named("Headphones (HyperX Cloud Alpha 2 Wireless Game)"),
            },
            "Chat is unused. Calls go to Headphones (HyperX Cloud Alpha 2 Wireless Game)",
        ),
        (
            Routing::ChatUnused {
                communications: None,
            },
            "Chat is unused. Calls go to another device",
        ),
        (
            Routing::NotDefault {
                playback: named("Monitor (NVIDIA High Definition Audio)"),
            },
            "Game is not the default. Sound plays on Monitor (NVIDIA High Definition Audio)",
        ),
        (
            Routing::Missing,
            "Game and Chat not found. Windows lists no headset sound devices",
        ),
        (
            Routing::Unknown,
            "Sound routing unknown. Could not read Windows sound devices",
        ),
    ] {
        routing_answers(&mut rig, routing.clone());
        assert!(
            rig.harness.query_by_label(said).is_some(),
            "{routing:?} should read {said:?}"
        );
    }

    // The action hands Sound settings to the window's opener; nothing is changed in Windows.
    let _: Vec<_> = rig.cmds.try_iter().collect();
    rig.click("Open Sound settings");
    let opened: Vec<String> = rig
        .cmds
        .try_iter()
        .filter_map(|c| match c {
            WorkerCommand::OpenUrl(url) => Some(url),
            _ => None,
        })
        .collect();
    assert_eq!(opened, [headset::SOUND_SETTINGS_URL]);
    assert_eq!(headset::SOUND_SETTINGS_URL, "ms-settings:sound");
}

#[test]
fn the_routing_row_fits_under_the_balance_at_both_window_sizes() {
    use crate::audio_routing::Routing;
    let mut asleep = daemon_state();
    asleep.connection = ConnectionState::HeadsetSleeping;
    let long = "Speakers (USB Audio Interface With A Very Long Product Name 2.0)";
    let said = format!("Chat is unused. Calls go to {long}");
    for size in [DEFAULT_SIZE, MIN_SIZE] {
        for reduced_motion in [false, true] {
            for (state, mode) in [(daemon_state(), "live"), (asleep.clone(), "asleep")] {
                let tag = format!("{size:?} reduced_motion={reduced_motion} {mode}");
                let mut rig = rig_with_motion(size, state, reduced_motion);
                switch_page(&mut rig, "Headset");
                routing_answers(
                    &mut rig,
                    Routing::ChatUnused {
                        communications: Some(long.to_owned()),
                    },
                );
                rig.frames(20);
                let row = to_rect(rig.harness.get_by_label(&said).raw_bounds());
                let open = rig.harness.get_by_label("Open Sound settings");
                assert!(!open.is_disabled(), "{tag}: Sound settings works without the headset");
                let open = to_rect(open.raw_bounds());
                let balance = to_rect(
                    rig.harness
                        .get_by_role_and_label(Role::Slider, "Game and chat balance")
                        .raw_bounds(),
                );
                let tones = to_rect(rig.harness.get_by_label("Tones").raw_bounds());

                // Under the balance slider and above the headset sounds, and the left card still
                // fits inside its padding at the smallest size.
                let card_right = (size[0] - 36.0 - 16.0) * 0.5 + 18.0;
                assert!(row.top() >= balance.bottom() && open.top() >= balance.bottom(), "{tag}");
                assert!(row.bottom() <= tones.top() && open.bottom() <= tones.top(), "{tag}");
                assert!(open.right() <= card_right - 18.0, "{tag}: {open:?}");
                assert!(tones.bottom() <= size[1] - 36.0, "{tag}: {tones:?} leaves the card");
                assert!(row.left() >= 18.0 && !row.shrink(1.0).intersects(open), "{tag}");
            }
        }
    }
}

// ---- WP-I: Per-game slots ----

/// Open apps the window lists for "Add app" (synthetic names).
const OPEN_APPS: [&str; 3] = ["game.exe", "racer.exe", "voice.exe"];

/// Click "Add app" and answer with `apps`; returns how many lists the window asked for.
fn add_app_list(rig: &mut Rig, apps: &[&str]) -> usize {
    let _: Vec<_> = rig.cmds.try_iter().collect();
    rig.click("Add app");
    let asked = rig
        .cmds
        .try_iter()
        .filter(|c| matches!(c, WorkerCommand::ListWindowApps))
        .count();
    let apps = apps.iter().map(|a| (*a).to_owned()).collect();
    rig.events.send(WorkerEvent::WindowApps(apps)).unwrap();
    rig.frames(3);
    asked
}

fn apps_switch(rig: &Rig) -> Option<Toggled> {
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Switch slots for apps")
        .toggled()
}

fn slot_apps(rig: &Rig, slot: u8) -> Vec<String> {
    rig.config()
        .auto_slots
        .apps_for(slot)
        .map(str::to_owned)
        .collect()
}

fn toast_text(rig: &Rig) -> Option<String> {
    rig.harness.state().toast.as_ref().map(|t| t.text.clone())
}

#[test]
fn slot_settings_add_and_remove_apps_of_the_active_slot_and_save_the_switch() {
    let mut rig = Rig::new(DEFAULT_SIZE, daemon_state());
    rig.click("Slot settings");
    // Off by default, with no apps.
    assert_eq!(apps_switch(&rig), Some(Toggled::False));
    assert!(rig.harness.query_by_label("No apps yet").is_some());

    // "Add app" asks for the open apps once and says so until they arrive.
    rig.click("Add app");
    let asked = rig
        .cmds
        .try_iter()
        .filter(|c| matches!(c, WorkerCommand::ListWindowApps))
        .count();
    assert_eq!(asked, 1);
    assert!(rig.harness.query_by_label("Looking for open apps…").is_some());
    let apps = OPEN_APPS.map(str::to_owned).to_vec();
    rig.events.send(WorkerEvent::WindowApps(apps)).unwrap();
    rig.frames(3);
    rig.click("game.exe");
    assert_eq!(slot_apps(&rig, 1), ["game.exe"]);
    assert!(rig.harness.query_by_label("racer.exe").is_none(), "the list closes on a pick");
    let sent = rig.applied();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].auto_slots.slot_for("game.exe"), Some(1));
    assert!(!sent[0].auto_slots.enabled);
    assert_eq!(
        toast_text(&rig).as_deref(),
        Some("game.exe added. Turn on Switch slots for apps to use it.")
    );

    // The switch saves at once.
    rig.harness
        .get_by_role_and_label(Role::CheckBox, "Switch slots for apps")
        .click();
    rig.frames(3);
    assert_eq!(apps_switch(&rig), Some(Toggled::True));
    assert!(rig.applied().last().unwrap().auto_slots.enabled);

    // The list leaves out the apps this slot already has.
    assert_eq!(add_app_list(&mut rig, &OPEN_APPS), 1);
    assert!(rig.harness.query_by_label("game.exe").is_none());
    rig.click("voice.exe");
    assert_eq!(slot_apps(&rig, 1), ["game.exe", "voice.exe"]);
    let slot1 = rig.config().slot_name(1);
    assert_eq!(toast_text(&rig), Some(format!("voice.exe switches to {slot1}")));

    // Remove buttons take one app off.
    rig.click("Remove game.exe");
    assert_eq!(slot_apps(&rig, 1), ["voice.exe"]);
    assert_eq!(rig.applied().last().unwrap().auto_slots.slot_for("game.exe"), None);

    // The drawer shows the active slot's apps; adding one there moves it from its old slot.
    rig.click("Slot 2");
    assert!(rig.harness.query_by_label("No apps yet").is_some());
    assert!(rig.harness.query_by_label("Remove voice.exe").is_none());
    assert_eq!(add_app_list(&mut rig, &OPEN_APPS), 1);
    rig.click("voice.exe");
    assert_eq!(slot_apps(&rig, 2), ["voice.exe"]);
    assert!(slot_apps(&rig, 1).is_empty());

    // What the daemon saves loads back the same, and a new window shows it.
    let sent = rig.applied().pop().unwrap();
    let reloaded = Config::from_toml_str(&toml::to_string_pretty(&sent).unwrap()).unwrap();
    assert_eq!(reloaded.auto_slots, sent.auto_slots);
    assert!(reloaded.auto_slots.enabled);
    assert_eq!(reloaded.auto_slots.slot_for("VOICE.EXE"), Some(2));
    assert_eq!(reloaded.auto_slots.rules.len(), 1);
    let mut state = daemon_state();
    state.config = reloaded;
    state.onboard_profiles.as_mut().unwrap().confirmed_active_slot = Some(2);
    let mut again = Rig::new(DEFAULT_SIZE, state);
    again.click("Slot settings");
    assert!(again.harness.query_by_label("Remove voice.exe").is_some());
    assert_eq!(apps_switch(&again), Some(Toggled::True));
}

#[test]
fn the_slot_settings_drawer_with_apps_fits_both_window_sizes() {
    let mut asleep = daemon_state();
    asleep.connection = ConnectionState::HeadsetSleeping;
    for (size, reduced_motion) in [(DEFAULT_SIZE, false), (MIN_SIZE, false), (MIN_SIZE, true)] {
        for (base, mode) in [(daemon_state(), "live"), (asleep.clone(), "asleep")] {
            let tag = format!("{size:?} reduced_motion={reduced_motion} {mode}");
            let mut state = base;
            state.config.auto_slots.enabled = true;
            state.config.auto_slots.add("game.exe", 1);
            state.config.auto_slots.add("voice.exe", 1);
            state.config.auto_slots.add("racer.exe", 2);
            let mut rig = rig_with_motion(size, state, reduced_motion);
            rig.click("Slot settings");
            rig.frames(10);
            let rect = |rig: &Rig, role: Role, label: &str| {
                to_rect(rig.harness.get_by_role_and_label(role, label).raw_bounds())
            };

            // One row between the name and the backup, inside the drawer above the curve.
            let color = rect(&rig, Role::RadioButton, "Slot color Red");
            let restore = rect(&rig, Role::Button, "Restore backup");
            let equalizer = rect(&rig, Role::CheckBox, "Equalizer");
            let row = [
                rect(&rig, Role::Button, "Remove game.exe"),
                rect(&rig, Role::Button, "Remove voice.exe"),
                rect(&rig, Role::Button, "Add app"),
                rect(&rig, Role::CheckBox, "Switch slots for apps"),
            ];
            for r in row {
                assert!(r.top() >= color.bottom() && r.bottom() <= restore.top(), "{tag}: {r:?}");
            }
            assert!(restore.bottom() < equalizer.top(), "{tag}: {restore:?} {equalizer:?}");
            assert!(row[0].right() < row[1].left() && row[1].right() < row[2].left(), "{tag}");
            assert!(row[2].right() < row[3].left(), "{tag}");
            assert!(rig.harness.query_by_label("Remove racer.exe").is_none(), "{tag}");

            // Every control of the curve card stays inside it and clear of the others.
            let card = Rect::from_min_max(
                Pos2::new(18.0 + 264.0 + 16.0 + 18.0, 68.0),
                Pos2::new(size[0] - 36.0, size[1] - 36.0),
            );
            let mut seen: Vec<(String, Rect)> = Vec::new();
            for role in [
                Role::Button,
                Role::CheckBox,
                Role::RadioButton,
                Role::Slider,
                Role::TextInput,
            ] {
                for node in rig.harness.query_all_by_role(role) {
                    let r = to_rect(node.raw_bounds());
                    if r.center().x < card.left() || r.top() < 68.0 {
                        continue;
                    }
                    let name = node.label().unwrap_or_default();
                    assert!(card.expand(0.5).contains_rect(r), "{tag}: {name} leaves the card: {r:?}");
                    seen.push((name, r.shrink(1.0)));
                }
            }
            for (i, (a, ra)) in seen.iter().enumerate() {
                for (b, rb) in &seen[i + 1..] {
                    assert!(!ra.intersects(*rb), "{tag}: {a} {ra:?} overlaps {b} {rb:?}");
                }
            }
            assert!(seen.len() > 20, "{tag}: only {} controls", seen.len());
            // Screen readers can name every control of the curve card.
            let unnamed: Vec<String> = rig
                .harness
                .query_all(egui_kittest::kittest::By::new().predicate(|node| {
                    let name = if node.role() == Role::Label {
                        node.value()
                    } else {
                        node.label()
                    };
                    (node.is_focusable() || node.is_clickable())
                        && name.is_none_or(|n| n.trim().is_empty())
                        && node.raw_bounds().is_some_and(|b| b.x0 as f32 >= card.left() - 0.5)
                }))
                .map(|node| format!("{:?} at {:?}", node.role(), node.raw_bounds()))
                .collect();
            assert!(unnamed.is_empty(), "{tag}: {unnamed:?}");

            // The app list opens inside the window, even with long names.
            let long = "a-launcher-with-a-very-long-executable-name-for-testing.exe";
            add_app_list(&mut rig, &["racer.exe", long, "zeta.exe"]);
            let window = Rect::from_min_size(Pos2::ZERO, Vec2::from(size));
            for app in ["racer.exe", long, "zeta.exe"] {
                let r = to_rect(rig.harness.get_by_label(app).raw_bounds());
                assert!(window.contains_rect(r), "{tag}: {app} {r:?}");
            }
        }
    }
}

// ---- Review wave 2: Re-apply reaches the daemon forced ----

#[test]
fn re_apply_asks_the_daemon_to_write_the_slot_again_and_apply_does_not() {
    let force_of = |cmd| match config_request(cmd) {
        Some(IpcRequest::UpdateConfig { force, config }) => Some((force, *config == Config::default())),
        _ => None,
    };
    // Settings > Troubleshooting > Re-apply EQ now is `--force-apply`: `force: true`.
    assert_eq!(force_of(WorkerCommand::ReapplyConfig(Box::default())), Some((true, true)));
    assert_eq!(force_of(WorkerCommand::ApplyConfig(Box::default())), Some((false, true)));
    assert_eq!(force_of(WorkerCommand::PollState), None);
}

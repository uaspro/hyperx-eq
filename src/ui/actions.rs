//! What a station key does: pick a key on the picture, a gesture, then tap a picture of the action.

use super::StudioApp;
use super::station::Zone;
use super::theme::{self, icon};
use super::widgets::{self, Kind, Mark, Tone};
use crate::buttons::{
    ALL_CONSUMER_ACTIONS, ActionHostDependency, CENTER_MIC_CONTROL_NOTE, CURATED_KEYBOARD_KEYS,
    CURATED_MEDIADAC_ACTIONS, ConsumerAction, HidKeyboardKey, MediaDacAction, STANDARD_GESTURES,
    STATION_KEYS, StationAction, StationButtonTable, StationGesture, hardware_remap_status,
    station_key_info,
};
use crate::indicators::StatusKeys;
use crate::protocol::STATION_BUTTON_COUNT;

use eframe::egui::{self, Align, Layout, Sense, Ui, Vec2};

/// How an action looks on a tile and on the key in the station picture.
pub(super) struct ActionVisual {
    pub glyph: &'static str,
    pub mark: Mark,
    /// Name on the key in the station picture.
    pub short: String,
    /// Name on the action tile, unique within its group.
    pub tile: String,
}

/// Groups of actions, each shown as its own grid of tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActionGroup {
    Mic,
    Mix,
    Sound,
    Media,
    Keys,
}

const GROUPS: [ActionGroup; 5] = [
    ActionGroup::Mic,
    ActionGroup::Mix,
    ActionGroup::Sound,
    ActionGroup::Media,
    ActionGroup::Keys,
];

impl ActionGroup {
    fn label(self) -> &'static str {
        match self {
            Self::Mic => "Mic",
            Self::Mix => "Mix",
            Self::Sound => "Sound",
            Self::Media => "Media",
            Self::Keys => "Keys",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Self::Mic => icon::MIC,
            Self::Mix => icon::GAME,
            Self::Sound => icon::VOLUME,
            Self::Media => icon::MUSIC,
            Self::Keys => icon::KEYBOARD,
        }
    }

    fn actions(self) -> Vec<StationAction> {
        match self {
            Self::Mic | Self::Mix | Self::Sound => CURATED_MEDIADAC_ACTIONS
                .iter()
                .map(|&m| StationAction::MediaDac(m))
                .filter(|&a| Self::of(a) == self)
                .collect(),
            Self::Media => ALL_CONSUMER_ACTIONS
                .iter()
                .map(|&c| StationAction::Consumer(c))
                .collect(),
            Self::Keys => CURATED_KEYBOARD_KEYS
                .iter()
                .map(|&(code, _)| StationAction::Keyboard(HidKeyboardKey(code)))
                .collect(),
        }
    }

    fn of(action: StationAction) -> Self {
        use MediaDacAction as M;
        match action {
            StationAction::MediaDac(
                M::ChatMixPage | M::ChatMixGameUp | M::ChatMixChatUp | M::ChatMixCenter,
            ) => Self::Mix,
            StationAction::MediaDac(
                M::PlaybackMute
                | M::PlaybackVolumePage
                | M::PlaybackVolumeUp
                | M::PlaybackVolumeDown
                | M::EqSelectPage
                | M::EqSlot1
                | M::EqSlot2
                | M::EqSlot3
                | M::BrightnessPage
                | M::VuMeterPlayback
                | M::BluetoothVolumePage
                | M::BluetoothPlayPause,
            ) => Self::Sound,
            StationAction::Consumer(_) => Self::Media,
            StationAction::Keyboard(_) => Self::Keys,
            _ => Self::Mic,
        }
    }
}

pub(super) fn action_visual(action: StationAction) -> ActionVisual {
    use MediaDacAction as M;
    let (glyph, mark, short): (&str, Mark, String) = match action {
        StationAction::None => (icon::MINUS, Mark::None, "Nothing".to_owned()),
        StationAction::Disabled => (icon::POWER, Mark::None, "Off".to_owned()),
        StationAction::Unknown { .. } => (icon::WARNING, Mark::None, "Custom".to_owned()),
        StationAction::Keyboard(k) => ("", Mark::None, k.short_label()),
        StationAction::Consumer(c) => {
            let (g, m, s) = match c {
                ConsumerAction::PlayPause => (icon::PLAY, Mark::None, "Play/pause"),
                ConsumerAction::NextTrack => (icon::NEXT, Mark::None, "Next"),
                ConsumerAction::PrevTrack => (icon::PREVIOUS, Mark::None, "Previous"),
                ConsumerAction::Stop => (icon::STOP, Mark::None, "Stop"),
                ConsumerAction::SystemMute => (icon::MUTED, Mark::Text("PC"), "PC mute"),
                ConsumerAction::VolumeUp => (icon::VOLUME, Mark::Up, "PC volume"),
                ConsumerAction::VolumeDown => (icon::VOLUME, Mark::Down, "PC volume"),
            };
            (g, m, s.to_owned())
        }
        StationAction::MediaDac(m) => {
            let (g, k, s) = match m {
                M::PlaybackVolumePage => (icon::VOLUME, Mark::Knob, "Volume"),
                M::PlaybackVolumeUp => (icon::VOLUME, Mark::Up, "Volume"),
                M::PlaybackVolumeDown => (icon::VOLUME, Mark::Down, "Volume"),
                M::PlaybackMute => (icon::MUTED, Mark::None, "Mute"),
                M::MicGainPage => (icon::MIC, Mark::Knob, "Mic gain"),
                M::MicVolumeUp => (icon::MIC, Mark::Up, "Mic gain"),
                M::MicVolumeDown => (icon::MIC, Mark::Down, "Mic gain"),
                M::MicMute => (icon::MIC_OFF, Mark::None, "Mic mute"),
                M::MicAdvanced => (icon::MIC, Mark::Text("+"), "Mic extra"),
                M::ChatMixPage => (icon::GAME, Mark::Knob, "Game/Chat"),
                M::ChatMixGameUp => (icon::GAME, Mark::Up, "More game"),
                M::ChatMixChatUp => (icon::VOICE, Mark::Up, "More chat"),
                M::ChatMixCenter => (icon::CENTER, Mark::None, "Center mix"),
                M::SidetonePage => (icon::HEADSET, Mark::Knob, "Sidetone"),
                M::SidetoneUp => (icon::HEADSET, Mark::Up, "Sidetone"),
                M::SidetoneDown => (icon::HEADSET, Mark::Down, "Sidetone"),
                M::SidetoneToggle => (icon::HEADSET, Mark::Toggle, "Sidetone"),
                M::EqSelectPage => (icon::EQUALIZER, Mark::Knob, "EQ slot"),
                M::EqSlot1 => (icon::EQUALIZER, Mark::Text("1"), "EQ slot 1"),
                M::EqSlot2 => (icon::EQUALIZER, Mark::Text("2"), "EQ slot 2"),
                M::EqSlot3 => (icon::EQUALIZER, Mark::Text("3"), "EQ slot 3"),
                M::BrightnessPage => (icon::LIGHT, Mark::Knob, "Brightness"),
                M::VuMeterMic => (icon::MIC, Mark::Text("VU"), "Mic meter"),
                M::VuMeterPlayback => (icon::VOLUME, Mark::Text("VU"), "Meter"),
                M::BluetoothVolumePage => (icon::BLUETOOTH, Mark::Knob, "BT volume"),
                M::BluetoothPlayPause => (icon::PLAY, Mark::Text("BT"), "BT play"),
            };
            (g, k, s.to_owned())
        }
    };
    let tile = match (mark, action) {
        (Mark::Knob, StationAction::MediaDac(M::ChatMixPage)) => "Mix knob".to_owned(),
        (Mark::Knob, _) => format!("{short} knob"),
        (Mark::Up, _) => format!("{short} +"),
        (Mark::Down, _) => format!("{short} −"),
        (Mark::Toggle, _) => format!("{short} on/off"),
        _ => short.clone(),
    };
    ActionVisual {
        glyph,
        mark,
        short,
        tile,
    }
}

/// Name of an action in sentences, e.g. "Mic mute" or "Does nothing".
fn action_name(action: StationAction) -> String {
    match action {
        StationAction::None => "Does nothing".to_owned(),
        other => other.label(),
    }
}

/// Plain-language explanation shown when hovering a tile.
fn action_tip(action: StationAction) -> String {
    use MediaDacAction as M;
    match action {
        StationAction::MediaDac(M::PlaybackVolumePage) => "The knob changes the volume".into(),
        StationAction::MediaDac(M::MicGainPage) => "The knob changes the mic gain".into(),
        StationAction::MediaDac(M::ChatMixPage) => "The knob changes the Game/Chat mix".into(),
        StationAction::MediaDac(M::SidetonePage) => "The knob changes the sidetone".into(),
        StationAction::MediaDac(M::EqSelectPage) => "The knob picks the EQ slot".into(),
        StationAction::MediaDac(M::BrightnessPage) => "The knob changes the brightness".into(),
        StationAction::MediaDac(M::BluetoothVolumePage) => {
            "The knob changes the Bluetooth volume".into()
        }
        StationAction::Keyboard(k) => format!(
            "Presses {} on the PC. Give F13–F24 a job in Settings › PC shortcuts.",
            k.short_label()
        ),
        other => other.label(),
    }
}

impl StudioApp {
    pub(super) fn draw_action_tab(&mut self, ui: &mut Ui) {
        let Zone::Button(idx) = self.zone else {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(icon::ROTATE)
                        .font(theme::icons(40.0))
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(8.0);
                widgets::heading(ui, "The knob sets the volume");
                widgets::note(ui, "Pick a key to change what it does.");
                ui.add_space(6.0);
                widgets::note(ui, CENTER_MIC_CONTROL_NOTE);
            });
            return;
        };
        let key_num = (idx.min(STATION_BUTTON_COUNT - 1) + 1) as u8;
        let info = station_key_info(key_num).unwrap_or(&STATION_KEYS[0]);
        let remap_status = hardware_remap_status(self.state.mcu_fw);
        let confirmed = self.confirmed_button_table();
        let effective = self.effective_button_table();
        let has_draft = self.has_button_draft_changes();
        let can_edit = self.station_connected()
            && remap_status.is_supported()
            && confirmed.is_some()
            && self.buttons_in_flight == 0;
        let has_backup = self
            .state
            .station_buttons
            .as_ref()
            .and_then(|b| b.backup.as_ref())
            .is_some();
        let read_error = self
            .state
            .station_buttons
            .as_ref()
            .and_then(|b| b.error.clone());
        ui.spacing_mut().item_spacing.y = 8.0;

        // Key name and whether its actions are saved.
        ui.horizontal(|ui| {
            widgets::heading(ui, &format!("Key {}", info.number));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let key_changed = has_draft
                    && confirmed.as_ref().is_some_and(|conf| {
                        effective.as_ref().is_some_and(|eff| {
                            STANDARD_GESTURES
                                .into_iter()
                                .any(|g| eff.get(key_num, g) != conf.get(key_num, g))
                        })
                    });
                let (tag, tone) = if self.buttons_in_flight > 0 {
                    ("Saving…", Tone::Neutral)
                } else if key_changed {
                    ("Changed", Tone::Warn)
                } else if can_edit {
                    ("Saved", Tone::Good)
                } else if !self.station_connected() {
                    ("Offline", Tone::Neutral)
                } else if !remap_status.is_supported() {
                    ("Not supported", Tone::Warn)
                } else {
                    ("Unavailable", Tone::Warn)
                };
                widgets::pill(ui, tag, tone)
                    .on_hover_text(ActionHostDependency::OnboardHardware.badge());
            });
        });

        // Tap, double tap or hold: each can do something different.
        let gest_rect = ui
            .allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::hover())
            .0;
        let gestures = [("", "Tap"), ("", "Double"), ("", "Hold")];
        let gest_idx = match self.selected_gesture {
            StationGesture::Tap => 0,
            StationGesture::DoubleTap => 1,
            StationGesture::Hold => 2,
            StationGesture::Other(_) => 0,
        };
        if let Some(next) = widgets::segmented(ui, gest_rect, "station-gesture", &gestures, gest_idx)
        {
            self.selected_gesture = match next {
                0 => StationGesture::Tap,
                1 => StationGesture::DoubleTap,
                _ => StationGesture::Hold,
            };
        }

        let factory_table = StationButtonTable::factory_default();
        let confirmed_action = confirmed
            .as_ref()
            .and_then(|t| t.get(key_num, self.selected_gesture))
            .map(|r| r.action())
            .unwrap_or_else(|| {
                factory_table
                    .get(key_num, self.selected_gesture)
                    .map(|r| r.action())
                    .unwrap_or(StationAction::None)
            });
        let effective_action = effective
            .as_ref()
            .and_then(|t| t.get(key_num, self.selected_gesture))
            .map(|r| r.action())
            .unwrap_or(confirmed_action);

        // Open the group of the current action whenever another key or gesture is picked.
        let target = (key_num, self.selected_gesture);
        if self.action_group_for != Some(target) {
            self.action_group_for = Some(target);
            self.action_group = ActionGroup::of(effective_action);
        }

        let mut chosen: Option<StationAction> = None;
        let suggested_mic = effective.as_ref().and_then(|t| t.suggested_mic_mute_key());
        let suggested_side = effective.as_ref().and_then(|t| t.suggested_sidetone_key());
        widgets::well(ui, |ui| {
            ui.horizontal(|ui| {
                let v = action_visual(effective_action);
                let (r, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                if v.glyph.is_empty() {
                    widgets::icon_badge(ui.painter(), r.center(), icon::KEYBOARD, theme::ACCENT);
                } else {
                    widgets::icon_badge(ui.painter(), r.center(), v.glyph, theme::ACCENT);
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let changed = effective_action != confirmed_action;
                    ui.label(
                        egui::RichText::new(action_name(effective_action))
                            .font(theme::strong(13.0))
                            .color(if changed { theme::AMBER } else { theme::TEXT }),
                    );
                    let sub = if !self.station_connected() {
                        "Connect the base station".to_owned()
                    } else if !remap_status.is_supported() {
                        remap_status.summary()
                    } else if let Some(err) = read_error.as_deref() {
                        format!("Couldn't read the keys: {err}")
                    } else if changed {
                        format!("Was: {}", action_name(confirmed_action))
                    } else {
                        format!("{} · {}", self.selected_gesture.label(), info.position)
                    };
                    widgets::note(ui, &sub);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if effective_action != StationAction::None
                        && widgets::small_icon_button(ui, icon::CLOSE, "Do nothing", can_edit, false)
                    {
                        chosen = Some(StationAction::None);
                    }
                });
            });
            let ind = &mut self.state.config.lighting.indicators;
            // Automatic status keys already follow the key with this action; offer a link only
            // when the light would stay on another key.
            let lit = StatusKeys::resolve(ind, effective.as_ref());
            let lights_here = |key: Option<usize>| key == Some(key_num as usize - 1);
            let mut linked = None;
            if suggested_mic == Some(key_num) && !lights_here(lit.mic_mute) {
                if widgets::chip(ui, "Light red when mic is muted", "Link Mic LED", true, false) {
                    ind.choose_mic_mute_key(key_num);
                    linked = Some("Mic-mute light");
                }
            } else if suggested_side == Some(key_num)
                && !lights_here(lit.sidetone)
                && widgets::chip(ui, "Light purple with sidetone", "Link Sidetone LED", true, false)
            {
                ind.choose_sidetone_key(key_num);
                linked = Some("Sidetone light");
            }
            if let Some(what) = linked {
                self.toast(format!("{what} moved to key {key_num}"));
            }
            if self.station_connected()
                && remap_status.is_supported()
                && confirmed.is_none()
                && self.state.station_buttons.is_some()
                && widgets::chip(ui, "Try again", "Retry read", self.buttons_in_flight == 0, false)
            {
                self.refresh_station_buttons();
            }
        });

        // Group picker, then the pictures of that group's actions.
        let group_rect = ui
            .allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::hover())
            .0;
        let items: Vec<(&str, &str)> = GROUPS.iter().map(|g| (g.glyph(), g.label())).collect();
        let current = GROUPS.iter().position(|g| *g == self.action_group).unwrap_or(0);
        if let Some(i) = widgets::segmented(ui, group_rect, "action-groups", &items, current) {
            self.action_group = GROUPS[i];
        }

        let footer_h = 44.0;
        let list_h = (ui.available_height() - footer_h).max(80.0);
        let group = self.action_group;
        egui::ScrollArea::vertical()
            .id_salt(("station-key-actions", group as u8))
            .max_height(list_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_enabled_ui(can_edit, |ui| {
                    let actions = group.actions();
                    let cols = if group == ActionGroup::Keys { 5 } else { 4 };
                    let gap = 6.0;
                    let w = (ui.available_width() - gap * (cols - 1) as f32) / cols as f32;
                    let h = if group == ActionGroup::Keys { 40.0 } else { 72.0 };
                    ui.spacing_mut().item_spacing = Vec2::splat(gap);
                    for row in actions.chunks(cols) {
                        ui.horizontal(|ui| {
                            for &action in row {
                                let v = action_visual(action);
                                if widgets::tile(
                                    ui,
                                    Vec2::new(w, h),
                                    v.glyph,
                                    v.mark,
                                    &v.tile,
                                    &format!("Assign {}", action.label()),
                                    &action_tip(action),
                                    effective_action == action,
                                ) {
                                    chosen = Some(action);
                                }
                            }
                        });
                    }
                });
            });

        if let Some(new_action) = chosen
            && let Some(ref conf) = confirmed
        {
            let mut draft = self.button_draft.clone().unwrap_or_else(|| conf.clone());
            if draft
                .set(key_num, self.selected_gesture, new_action)
                .is_ok()
            {
                self.button_draft = (draft != *conf).then_some(draft);
                self.confirm_restore_buttons = false;
            }
        }

        // Footer: save or drop changes; otherwise put keys back the way they were.
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if has_draft {
                    ui.add_enabled_ui(can_edit, |ui| {
                        if widgets::button(ui, Some(icon::CHECK), "Apply", Kind::Primary)
                            .on_hover_text("Save the changed keys to the base station")
                            .clicked()
                        {
                            self.apply_button_draft();
                        }
                    });
                    ui.add_enabled_ui(self.buttons_in_flight == 0, |ui| {
                        if widgets::button(ui, None, "Cancel", Kind::Quiet).clicked() {
                            self.button_draft = None;
                            self.confirm_restore_buttons = false;
                        }
                    });
                    return;
                }
                let restore_factory = !has_backup;
                if self.confirm_restore_buttons {
                    if widgets::named_button(
                        ui,
                        Some(icon::RESTORE),
                        "Reset all 6",
                        "Confirm restore all 6 keys",
                        Kind::Primary,
                    )
                    .clicked()
                    {
                        self.restore_all_station_keys(restore_factory);
                    }
                    if widgets::named_button(ui, None, "Keep", "Cancel restore all", Kind::Quiet)
                        .clicked()
                    {
                        self.confirm_restore_buttons = false;
                    }
                    return;
                }
                ui.add_enabled_ui(can_edit, |ui| {
                    if widgets::named_button(
                        ui,
                        Some(icon::RESTORE),
                        "Reset key",
                        &format!("Restore Key {key_num}"),
                        Kind::Quiet,
                    )
                    .on_hover_text("Put back this key's original actions")
                    .clicked()
                    {
                        self.restore_station_key(key_num, restore_factory);
                    }
                    if widgets::named_button(
                        ui,
                        None,
                        "Reset all",
                        "Restore all 6 station keys",
                        Kind::Quiet,
                    )
                    .on_hover_text("Put back the original actions of all six keys")
                    .clicked()
                    {
                        self.confirm_restore_buttons = true;
                    }
                });
            });
        });
    }
}

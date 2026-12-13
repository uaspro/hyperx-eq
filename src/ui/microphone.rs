//! Live microphone and monitoring controls, with app-saved quick settings.

use super::{SYNC_DEBOUNCE, StudioApp, WorkerCommand, widgets};
use crate::config::MicrophonePresets;
use crate::engine::MicrophoneChange;
use crate::ipc::MicrophoneState;
use crate::protocol::MAX_MICROPHONE_LEVEL;
use eframe::egui::{self, Pos2, Rect, Ui};
use widgets::Kind;

impl StudioApp {
    fn live_microphone(&self) -> Option<MicrophoneState> {
        self.state.live_microphone().filter(|_| self.connected())
    }

    fn send_microphone(&mut self, change: MicrophoneChange) {
        if self.microphone_in_flight.is_none()
            && let Some(mic) = self.live_microphone()
        {
            self.microphone_in_flight = Some(change);
            self.send(WorkerCommand::SetMicrophone {
                change,
                session: mic.session,
            });
        }
    }

    pub(super) fn cancel_microphone_edits(&mut self) {
        self.microphone_gain_edit = None;
        self.sidetone_edit = None;
    }

    pub(super) fn flush_microphone_edits(&mut self, released: bool) {
        let Some(mic) = self.live_microphone() else {
            self.cancel_microphone_edits();
            return;
        };
        if !mic.settings.monitoring {
            self.sidetone_edit = None;
        }
        if self.microphone_in_flight.is_some() {
            return;
        }
        let ready = |at| released || self.now - at >= SYNC_DEBOUNCE;
        if let Some((level, at)) = self.microphone_gain_edit
            && ready(at)
        {
            self.microphone_gain_edit = None;
            if level != mic.settings.gain {
                self.send_microphone(MicrophoneChange::Gain(level));
                return;
            }
        }
        if let Some((level, at)) = self.sidetone_edit
            && ready(at)
        {
            self.sidetone_edit = None;
            if level != mic.settings.sidetone {
                self.send_microphone(MicrophoneChange::Sidetone(level));
            }
        }
    }

    pub(super) fn draw_microphone(&mut self, ui: &mut Ui, rect: Rect) {
        let split = rect.center().x;
        let controls = Rect::from_min_max(rect.min, Pos2::new(split - 7.0, rect.bottom()));
        let quick = Rect::from_min_max(Pos2::new(split + 7.0, rect.top()), rect.max);
        let mic = self.live_microphone();
        let idle = self.microphone_in_flight.is_none();

        widgets::card(ui, controls, |ui| {
            ui.spacing_mut().slider_width = 154.0;
            widgets::heading(ui, "Microphone input");
            widgets::note(
                ui,
                if let Some(mic) = mic {
                    if mic.muted {
                        "Microphone muted"
                    } else {
                        "Microphone live"
                    }
                } else if self.connected() {
                    "Waiting for microphone status from the background service."
                } else {
                    "Connect the headset to change microphone settings."
                },
            );
            ui.add_space(12.0);
            let mut muted = mic.is_some_and(|mic| mic.muted);
            if ui
                .add_enabled(
                    idle && mic.is_some(),
                    egui::Checkbox::new(&mut muted, "Mute microphone"),
                )
                .changed()
            {
                self.send_microphone(MicrophoneChange::Mute(muted));
            }
            let gain = self
                .microphone_gain_edit
                .map(|(level, _)| level)
                .or(match self.microphone_in_flight {
                    Some(MicrophoneChange::Gain(level)) => Some(level),
                    _ => None,
                })
                .or(mic.map(|mic| mic.settings.gain));
            if let Some(level) = level_slider(ui, gain, mic.is_some(), "Microphone gain") {
                self.microphone_gain_edit = Some((level, self.now));
            }

            ui.add_space(18.0);
            ui.separator();
            ui.add_space(12.0);
            widgets::heading(ui, "Sidetone");
            let mut monitoring = mic.is_some_and(|mic| mic.settings.monitoring);
            if ui
                .add_enabled(
                    idle && mic.is_some(),
                    egui::Checkbox::new(&mut monitoring, "Enable microphone monitoring"),
                )
                .changed()
            {
                self.send_microphone(MicrophoneChange::Monitoring(monitoring));
            }
            let sidetone = self
                .sidetone_edit
                .map(|(level, _)| level)
                .or(match self.microphone_in_flight {
                    Some(MicrophoneChange::Sidetone(level)) => Some(level),
                    _ => None,
                })
                .or(mic.map(|mic| mic.settings.sidetone));
            let monitoring = mic.is_some_and(|mic| mic.settings.monitoring);
            if let Some(level) = level_slider(ui, sidetone, monitoring, "Sidetone level") {
                self.sidetone_edit = Some((level, self.now));
            }
            widgets::note(
                ui,
                if mic.is_some() && !monitoring {
                    "Monitoring is off. The headset remembers this level."
                } else {
                    "Sidetone lets you hear your voice through the headset."
                },
            );
            if !idle {
                ui.add_space(8.0);
                widgets::note(ui, "Confirming microphone change…");
            }
        });

        widgets::card(ui, quick, |ui| {
            widgets::heading(ui, "Quick settings");
            widgets::note(
                ui,
                "Save the current gain and sidetone settings to a preset. Applying a preset keeps your microphone mute state.",
            );
            ui.add_space(10.0);
            let ready = idle && self.microphone_gain_edit.is_none() && self.sidetone_edit.is_none();
            let mut preset_to_apply = None;
            let MicrophonePresets {
                gaming,
                meeting,
                late_night,
            } = &mut self.state.config.microphone_presets;
            for (name, slot) in [
                ("Gaming", gaming),
                ("Meeting", meeting),
                ("Late night", late_night),
            ] {
                // Defer the live request until the config borrow ends.
                let saved = *slot;
                let usable = saved.filter(|settings| settings.levels_valid());
                let mut apply = false;
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(ready && mic.is_some() && usable.is_some(), |ui| {
                        apply = widgets::button(ui, None, name, Kind::Quiet).clicked();
                    });
                    ui.add_enabled_ui(ready && mic.is_some(), |ui| {
                        if widgets::button(ui, None, &format!("Save {name}"), Kind::Quiet).clicked()
                            && let Some(mic) = mic
                        {
                            *slot = Some(mic.settings);
                        }
                    });
                });
                let summary = match (saved, usable) {
                    (_, Some(settings)) => format!(
                        "Gain {} / 20 · Monitoring {} · Sidetone {} / 20",
                        settings.gain,
                        if settings.monitoring { "on" } else { "off" },
                        settings.sidetone,
                    ),
                    (Some(_), None) => {
                        "Invalid saved levels. Save current settings to replace them.".to_owned()
                    }
                    (None, None) => "No settings saved".to_owned(),
                };
                widgets::note(ui, &summary);
                ui.add_space(10.0);
                if apply {
                    // The button is enabled only for validated saved settings.
                    preset_to_apply = usable;
                }
            }
            if let Some(settings) = preset_to_apply {
                self.send_microphone(MicrophoneChange::Preset(settings));
            }
        });
    }
}

fn level_slider(ui: &mut Ui, level: Option<u8>, enabled: bool, label: &str) -> Option<u8> {
    let mut value = level.unwrap_or_default();
    let slider = egui::Slider::new(&mut value, 0..=MAX_MICROPHONE_LEVEL)
        .step_by(1.0)
        .text(label)
        .show_value(level.is_some());
    ui.add_enabled(enabled, slider).changed().then_some(value)
}

//! Live microphone and monitoring controls.

use super::{SYNC_DEBOUNCE, StudioApp, WorkerCommand, theme, widgets};
use crate::engine::MicrophoneChange;
use crate::ipc::MicrophoneState;
use crate::protocol::MAX_MICROPHONE_LEVEL;
use eframe::egui::{self, Align, Layout, RichText, Ui};
use theme::icon;

const PERCENT_PER_STEP: u8 = 100 / MAX_MICROPHONE_LEVEL;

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

    /// Microphone card on the Headset page: mute, gain and sidetone.
    pub(super) fn draw_microphone_card(&mut self, ui: &mut Ui) {
        let mic = self.live_microphone();
        let pending = self.microphone_in_flight;
        let can_toggle = pending.is_none() && mic.is_some();
        let asleep = !self.service_down
            && self.state.connection == crate::ipc::ConnectionState::HeadsetSleeping;

        widgets::heading(ui, "Microphone");
        ui.add_space(4.0);
        ui.spacing_mut().item_spacing.y = 8.0;

        let muted = mic.is_some_and(|mic| mic.muted);
        let (status, tone) = match mic {
            Some(_) if muted => ("Mic muted", widgets::Tone::Warn),
            Some(_) => ("Mic on", widgets::Tone::Good),
            None if self.connected() => ("Unknown", widgets::Tone::Neutral),
            None if asleep => ("Asleep", widgets::Tone::Neutral),
            None => ("Offline", widgets::Tone::Neutral),
        };
        widgets::well(ui, |ui| {
            ui.add_enabled_ui(can_toggle, |ui| {
                if widgets::icon_switch_row(
                    ui,
                    if muted { icon::MIC_OFF } else { icon::MIC },
                    if muted { theme::AMBER } else { theme::TEXT_SOFT },
                    "Mute microphone",
                    "Mutes your voice in calls and games",
                    muted,
                    |ui| {
                        widgets::pill(ui, status, tone);
                    },
                ) {
                    self.send_microphone(MicrophoneChange::Mute(!muted));
                }
            });
        });

        let gain = self
            .microphone_gain_edit
            .map(|(level, _)| level)
            .or(match pending {
                Some(MicrophoneChange::Gain(level)) => Some(level),
                _ => None,
            })
            .or(mic.map(|mic| mic.settings.gain));
        widgets::well(ui, |ui| {
            if let Some(level) = level_slider(ui, "Microphone gain", gain, mic.is_some()) {
                self.microphone_gain_edit = Some((level, self.now));
            }
        });

        let monitoring = mic.is_some_and(|mic| mic.settings.monitoring);
        let level = self
            .sidetone_edit
            .map(|(level, _)| level)
            .or(match pending {
                Some(MicrophoneChange::Sidetone(level)) => Some(level),
                _ => None,
            })
            .or(mic.map(|mic| mic.settings.sidetone));
        widgets::well(ui, |ui| {
            ui.add_enabled_ui(can_toggle, |ui| {
                if widgets::icon_switch_row(
                    ui,
                    icon::HEADSET,
                    theme::TEXT_SOFT,
                    "Sidetone",
                    "Hear your own voice in the headset while you talk",
                    monitoring,
                    |_| {},
                ) {
                    self.send_microphone(MicrophoneChange::Monitoring(!monitoring));
                }
            });
            if let Some(level) = level_slider(ui, "Sidetone level", level, monitoring) {
                self.sidetone_edit = Some((level, self.now));
            }
        });

        let note = match pending {
            Some(_) => Some("Saving…"),
            None if mic.is_none() && asleep => Some("Wake the headset to change these."),
            None if mic.is_none() => Some("Connect the headset to change these."),
            None => None,
        };
        if let Some(note) = note {
            widgets::note(ui, note);
        }
    }
}

fn percent(level: u8) -> String {
    format!("{}%", level * PERCENT_PER_STEP)
}

fn level_slider(ui: &mut Ui, label: &str, level: Option<u8>, enabled: bool) -> Option<u8> {
    let mut value = level.unwrap_or_default() * PERCENT_PER_STEP;
    let title = ui
        .horizontal(|ui| {
            let title = ui.label(RichText::new(label).font(theme::strong(13.0)).color(if enabled { theme::TEXT } else { theme::TEXT_MUTED }));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let readout = match level {
                    Some(level) if enabled => percent(level),
                    Some(level) => format!("{} saved", percent(level)),
                    None => "—".to_owned(),
                };
                let color = if enabled {
                    theme::TEXT
                } else {
                    theme::TEXT_MUTED
                };
                ui.label(
                    RichText::new(readout)
                        .font(theme::strong(13.0))
                        .color(color),
                );
            });
            title
        })
        .inner;
    ui.scope(|ui| {
        ui.spacing_mut().slider_width = ui.available_width();
        ui.visuals_mut().selection.bg_fill = theme::ACCENT;
        let slider = egui::Slider::new(&mut value, 0..=100)
            .step_by(f64::from(PERCENT_PER_STEP))
            .trailing_fill(true)
            .show_value(false);
        let response = ui.add_enabled(enabled, slider).labelled_by(title.id);
        widgets::focus_ring(ui, &response, response.rect, 8);
        response.changed().then_some(value / PERCENT_PER_STEP)
    })
    .inner
}

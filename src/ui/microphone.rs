//! Live microphone and monitoring controls, with app-saved quick settings.

use super::{SYNC_DEBOUNCE, StudioApp, WorkerCommand, theme, widgets};
use crate::config::MicrophonePresets;
use crate::engine::MicrophoneChange;
use crate::ipc::MicrophoneState;
use crate::protocol::MAX_MICROPHONE_LEVEL;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, Pos2, Rect, RichText, Sense,
    Ui, Vec2,
};
use theme::icon;
use widgets::Kind;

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

    pub(super) fn draw_microphone(&mut self, ui: &mut Ui, rect: Rect) {
        let gap = 14.0;
        let controls_width = (rect.width() - gap) * 0.53;
        let input = Rect::from_min_size(rect.min, Vec2::new(controls_width, 200.0));
        let bottom = rect.bottom().min(rect.top() + 438.0);
        let sidetone = Rect::from_min_max(
            Pos2::new(rect.left(), input.bottom() + gap),
            Pos2::new(input.right(), bottom),
        );
        let presets = Rect::from_min_max(
            Pos2::new(input.right() + gap, rect.top()),
            Pos2::new(rect.right(), bottom),
        );
        let mic = self.live_microphone();
        let pending = self.microphone_in_flight;
        let can_toggle = pending.is_none() && mic.is_some();

        widgets::card(ui, input, |ui| {
            control_heading(
                ui,
                icon::MIC,
                "Microphone input",
                "Set how strongly your voice comes through in calls and games.",
            );
            let muted = mic.is_some_and(|mic| mic.muted);
            let (status, color) = match mic {
                Some(_) if muted => ("Mic muted", theme::AMBER),
                Some(_) => ("Mic unmuted", theme::GREEN),
                None if self.connected() => ("Mic status unavailable", theme::TEXT_MUTED),
                None => ("Connect headset to adjust", theme::TEXT_MUTED),
            };
            ui.horizontal(|ui| {
                status_pill(ui, status, color);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(can_toggle, |ui| {
                        let label = if muted {
                            "Unmute microphone"
                        } else {
                            "Mute microphone"
                        };
                        let kind = if muted { Kind::Quiet } else { Kind::Primary };
                        if widgets::button(ui, None, label, kind).clicked() {
                            self.send_microphone(MicrophoneChange::Mute(!muted));
                        }
                    });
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
            if let Some(level) = level_slider(ui, "Microphone gain", gain, mic.is_some()) {
                self.microphone_gain_edit = Some((level, self.now));
            }
            if matches!(
                pending,
                Some(MicrophoneChange::Gain(_) | MicrophoneChange::Mute(_))
            ) {
                widgets::note(ui, "Confirming microphone change…");
            }
        });

        widgets::card(ui, sidetone, |ui| {
            control_heading(
                ui,
                icon::HEADSET,
                "Sidetone",
                "Hear your own voice in your headphones as you speak.",
            );
            let monitoring = mic.is_some_and(|mic| mic.settings.monitoring);
            ui.horizontal(|ui| {
                let (status, color) = match mic {
                    Some(_) if monitoring => ("Sidetone on", theme::GREEN),
                    Some(_) => ("Sidetone off", theme::TEXT_SOFT),
                    None => ("Sidetone unavailable", theme::TEXT_MUTED),
                };
                status_pill(ui, status, color);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(can_toggle, |ui| {
                        let label = if monitoring {
                            "Turn off sidetone"
                        } else {
                            "Turn on sidetone"
                        };
                        if widgets::button(ui, None, label, Kind::Quiet).clicked() {
                            self.send_microphone(MicrophoneChange::Monitoring(!monitoring));
                        }
                    });
                });
            });

            let level = self
                .sidetone_edit
                .map(|(level, _)| level)
                .or(match pending {
                    Some(MicrophoneChange::Sidetone(level)) => Some(level),
                    _ => None,
                })
                .or(mic.map(|mic| mic.settings.sidetone));
            if let Some(level) = level_slider(ui, "Sidetone level", level, monitoring) {
                self.sidetone_edit = Some((level, self.now));
            }
            if matches!(
                pending,
                Some(MicrophoneChange::Sidetone(_) | MicrophoneChange::Monitoring(_))
            ) {
                widgets::note(ui, "Confirming sidetone change…");
            } else if mic.is_some() && !monitoring {
                widgets::note(ui, "Turn on sidetone to hear and adjust the saved level.");
            }
        });

        widgets::card(ui, presets, |ui| {
            control_heading(
                ui,
                icon::COPY,
                "Microphone presets",
                "Save the current levels and sidetone. Presets keep your mic mute state.",
            );
            let ready =
                can_toggle && self.microphone_gain_edit.is_none() && self.sidetone_edit.is_none();
            let current = mic.map(|mic| mic.settings);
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
                let saved = *slot;
                let usable = saved.filter(|settings| settings.levels_valid());
                let matches_current = usable.is_some() && usable == current;
                let summary = if let Some(settings) = usable {
                    let sidetone = percent(settings.sidetone);
                    let sidetone = if settings.monitoring {
                        sidetone
                    } else {
                        format!("off ({sidetone} saved)")
                    };
                    format!("Gain {} · Sidetone {sidetone}", percent(settings.gain))
                } else if saved.is_some() {
                    "Invalid levels. Save again to replace them.".to_owned()
                } else {
                    "No settings saved".to_owned()
                };
                Frame::new()
                    .fill(theme::WELL)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(name).font(theme::strong(14.5)));
                            if matches_current {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    status_pill(ui, "Matches headset", theme::GREEN);
                                });
                            }
                        });
                        widgets::note(ui, &summary);
                        ui.horizontal(|ui| {
                            let apply_label = format!("Apply {name}");
                            if ui.add_enabled_ui(ready && usable.is_some() && !matches_current, |ui| {
                                widgets::button(ui, None, &apply_label, Kind::Quiet).clicked()
                            }).inner {
                                preset_to_apply = usable;
                            }
                            let verb = if saved.is_some() { "Update" } else { "Save" };
                            let save_label = format!("{verb} {name}");
                            if ui.add_enabled_ui(ready && !matches_current, |ui| {
                                widgets::button(ui, None, &save_label, Kind::Quiet)
                                    .on_hover_text("Store the current microphone gain and sidetone settings")
                                    .clicked()
                            }).inner {
                                *slot = current;
                            }
                        });
                    });
            }
            if let Some(settings) = preset_to_apply {
                self.send_microphone(MicrophoneChange::Preset(settings));
            }
            if matches!(self.microphone_in_flight, Some(MicrophoneChange::Preset(_))) {
                widgets::note(ui, "Applying microphone preset…");
            }
        });
    }
}

fn control_heading(ui: &mut Ui, glyph: &str, title: &str, detail: &str) {
    ui.horizontal(|ui| {
        let (badge, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
        ui.painter().rect_filled(
            badge,
            CornerRadius::same(10),
            theme::alpha(theme::ACCENT, 0.14),
        );
        ui.painter().text(
            badge.center(),
            Align2::CENTER_CENTER,
            glyph,
            theme::icons(18.0),
            theme::ACCENT,
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            widgets::heading(ui, title);
            widgets::note(ui, detail);
        });
    });
}

fn status_pill(ui: &mut Ui, status: &str, color: Color32) {
    Frame::new()
        .fill(theme::mix(theme::RAISED, color, 0.12))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(status).font(theme::strong(12.0)).color(color));
        });
}

fn percent(level: u8) -> String {
    format!("{}%", level * PERCENT_PER_STEP)
}

fn level_slider(ui: &mut Ui, label: &str, level: Option<u8>, enabled: bool) -> Option<u8> {
    let mut value = level.unwrap_or_default() * PERCENT_PER_STEP;
    let title = ui
        .horizontal(|ui| {
            let title = ui.label(RichText::new(label).font(theme::strong(13.5)));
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
                        .font(theme::strong(14.5))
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

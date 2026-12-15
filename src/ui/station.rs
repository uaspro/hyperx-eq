//! Station page: one picture of the base station. Pick the knob or a key, then change its light
//! or what it does; status alerts and the lights mode apply to the whole station.

use super::theme::{self, icon, mix};
use super::widgets::{self, Kind};
use super::{StudioApp, WorkerCommand};
use crate::buttons::{HardwareRemapStatus, STANDARD_GESTURES, hardware_remap_status};
use crate::config::{AUTO_STATUS_KEY, RingLightMode, StationLightingConfig, StationLightingMode};
use crate::indicators::{
    COLOR_CHARGING_COMPLETE, COLOR_LOW_BATTERY, COLOR_MIC_MUTE, COLOR_MIX_GAME,
    COLOR_RF_DISCONNECT, COLOR_SIDETONE, CUE_HOLD, ConfirmedAudioIndicators, CueEvent,
    StatusAlert, StatusKeys, compose_button_colors, dim_key_srgb, render_preview_srgb,
    status_key_setting,
};
use crate::protocol::{STATION_BUTTON_COUNT, STATION_RING_LED_COUNT};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Layout, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2, WidgetInfo, WidgetType, epaint::RectShape,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Zone {
    Knob,
    Button(usize),
}

/// What the inspector next to the station picture edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StationTab {
    Light,
    Action,
    Alerts,
}

/// A cue playing on the picture (and on the station) for the same 2 seconds the station shows it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LocalPreview {
    cue: CueEvent,
    label: String,
    started_at: f64,
}

impl LocalPreview {
    fn new(cue: CueEvent, now: f64) -> Self {
        Self {
            label: cue.label(),
            cue,
            started_at: now,
        }
    }

    pub(super) fn is_animated(&self, lights: &StationLightingConfig, reduced_motion: bool) -> bool {
        !reduced_motion
            && render_preview_srgb(lights, StatusKeys::default(), self.cue, 0.0, false).animated
    }

    pub(super) fn is_over(&self, now: f64) -> bool {
        now - self.started_at >= CUE_HOLD.as_secs_f64()
    }

    fn elapsed(&self, now: f64) -> f32 {
        (now - self.started_at).max(0.0) as f32
    }
}

/// Factory function of each key, used until the station's own key table has been read.
pub(super) const BUTTONS: [(&str, &str); STATION_BUTTON_COUNT] = [
    (icon::MIC, "Mic gain"),
    (icon::GAME, "Game/Chat"),
    (icon::HEADSET, "Sidetone"),
    (icon::MUTED, "Mute"),
    (icon::EQUALIZER, "EQ"),
    (icon::PLAY, "Play"),
];

const EFFECTS: [(RingLightMode, &str); 4] = [
    (RingLightMode::Solid, "Solid"),
    (RingLightMode::Breathing, "Breathing"),
    (RingLightMode::Wave, "Wave"),
    (RingLightMode::ColorCycle, "Color cycle"),
];

const UNLIT: Color32 = Color32::from_rgb(44, 44, 56);
const INSPECTOR_W: f32 = 336.0;

impl StudioApp {
    pub(super) fn draw_station_page(&mut self, ui: &mut Ui, rect: Rect) {
        if self.preview_cue.as_ref().is_some_and(|p| p.is_over(self.now)) {
            self.preview_cue = None;
        }
        let right = Rect::from_min_max(Pos2::new(rect.right() - INSPECTOR_W, rect.top()), rect.max);
        let left = Rect::from_min_max(rect.min, Pos2::new(right.left() - 16.0, rect.bottom()));
        widgets::card(ui, left, |ui| self.draw_station(ui));
        widgets::card(ui, right, |ui| self.draw_inspector(ui));
    }

    /// Show `cue` on the picture and, when the station is connected, on the station itself.
    pub(super) fn preview_on_station(&mut self, cue: CueEvent) {
        self.preview_cue = Some(LocalPreview::new(cue, self.now));
        if self.station_connected() {
            self.send(WorkerCommand::PreviewCue(cue));
        }
    }

    fn draw_station(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        ui.allocate_ui(Vec2::new(full.width(), 34.0), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::icon_button(ui, icon::RESTORE, "Restore default lighting", true)
                    .clicked()
                {
                    self.state.config.lighting.restore_all_defaults();
                    self.preview_cue = None;
                    self.toast_undo("Default lighting restored");
                }
                ui.add_space(4.0);
                let mode = self.state.config.lighting.mode();
                let modes = [(icon::LIGHT, "On"), (icon::MOON, "Stealth"), (icon::POWER, "Off")];
                let selected = match mode {
                    StationLightingMode::Normal => 0,
                    StationLightingMode::Stealth => 1,
                    StationLightingMode::Off => 2,
                };
                let (mode_rect, _) = ui.allocate_exact_size(Vec2::new(258.0, 34.0), Sense::hover());
                if let Some(i) = widgets::segmented(ui, mode_rect, "lights-mode", &modes, selected) {
                    let lights = &mut self.state.config.lighting;
                    let alerts_turned_on = match i {
                        0 => {
                            lights.set_normal_mode();
                            false
                        }
                        1 => lights.enter_stealth_mode(),
                        _ => {
                            lights.set_all_off_mode();
                            false
                        }
                    };
                    if alerts_turned_on {
                        self.toast("Turned on the recommended Stealth alerts");
                    }
                }
                ui.interact(mode_rect, ui.id().with("lights-mode-tip"), Sense::hover())
                    .on_hover_text(
                        "On: your colors.  Stealth: dark until an alert.  Off: always dark.",
                    );
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    widgets::heading(ui, "Base station");
                });
            });
        });

        let footer = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - 30.0), full.max);
        let stage = Rect::from_min_max(
            Pos2::new(full.left(), full.top() + 46.0),
            Pos2::new(full.right(), footer.top() - 14.0),
        );
        self.draw_picture(ui, stage);

        let lights_mode = self.state.config.lighting.mode();
        let brightness_enabled =
            lights_mode != StationLightingMode::Off || self.state.config.lighting.volume_display;
        widgets::area(ui, footer, |ui| {
            if !brightness_enabled {
                ui.disable();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(icon::LIGHT)
                        .font(theme::icons(15.0))
                        .color(theme::TEXT_SOFT),
                )
                .on_hover_text("Brightness of the ring and keys");
                let w = ui.available_width() - 52.0;
                widgets::percent_slider(
                    ui,
                    &mut self.state.config.lighting.brightness,
                    "Brightness",
                    w,
                );
                ui.label(
                    egui::RichText::new(format!("{}%", self.state.config.lighting.brightness))
                        .font(theme::strong(13.0))
                        .color(theme::TEXT),
                );
            });
        });
    }

    /// The station picture. Clicking the knob or a key selects it for the inspector.
    fn draw_picture(&mut self, ui: &mut Ui, stage: Rect) {
        let time = self.clock();
        let painter = ui.painter_at(stage);
        painter.rect_filled(stage, CornerRadius::same(14), theme::WELL);

        let lights = self.state.config.lighting.clone();
        let confirmed_buttons = self.confirmed_button_table();
        let keys = StatusKeys::resolve(&lights.indicators, confirmed_buttons.as_ref());
        let active_preview = self.preview_cue.clone();
        let preview_frame = active_preview.as_ref().map(|p| {
            render_preview_srgb(&lights, keys, p.cue, p.elapsed(self.now), self.reduced_motion)
        });

        let target = if let Some(pf) = preview_frame {
            pf.brightness as f32 / 100.0
        } else if lights.mode() == StationLightingMode::Normal {
            lights.brightness as f32 / 100.0
        } else {
            0.0
        };
        // Fade instead of cutting when the lights mode changes.
        let level = if preview_frame.is_some() {
            target
        } else {
            ui.ctx().animate_value_with_time(
                ui.id().with("station-level"),
                target,
                ui.style().animation_time * 2.0,
            )
        };
        let editing_actions = self.station_tab == StationTab::Action;

        // One short line above the picture, only when there is something to know.
        let banner = if let Some(ref preview) = active_preview {
            Some((format!("Preview: {}", preview.label), theme::TEXT_SOFT))
        } else if editing_actions {
            self.action_banner()
        } else if lights.mode() == StationLightingMode::Stealth {
            Some(("Dark until an alert lights it".to_owned(), theme::TEXT_MUTED))
        } else {
            None
        };
        if let Some((text, color)) = banner {
            painter.text(
                Pos2::new(stage.center().x, stage.top() + 20.0),
                Align2::CENTER_CENTER,
                text,
                theme::body(12.0),
                color,
            );
        }

        let knob_c = Pos2::new(stage.left() + stage.width() * 0.25, stage.center().y + 4.0);
        let knob_r = (stage.width() * 0.18).min(stage.height() * 0.32);
        let knob = ui.interact(
            Rect::from_center_size(knob_c, Vec2::splat(knob_r * 2.5)),
            ui.id().with("zone-knob"),
            Sense::click(),
        );
        knob.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::RadioButton,
                ui.is_enabled(),
                self.zone == Zone::Knob,
                "Volume knob",
            )
        });
        if knob.clicked() {
            self.zone = Zone::Knob;
            if self.station_tab == StationTab::Alerts {
                self.station_tab = StationTab::Light;
            }
        }
        let sel = ui
            .ctx()
            .animate_bool_responsive(knob.id, self.zone == Zone::Knob);
        let hover = ui
            .ctx()
            .animate_bool_responsive(knob.id.with("hover"), knob.hovered());

        let ring_leds: [[u8; 3]; STATION_RING_LED_COUNT] = if let Some(pf) = preview_frame {
            pf.ring
        } else if lights.mode() == StationLightingMode::Normal && lights.ring_enabled && level > 0.0
        {
            std::array::from_fn(|i| {
                let frac = i as f32 / STATION_RING_LED_COUNT as f32;
                ring_color(lights.ring_mode, lights.ring_color, frac, time)
            })
        } else {
            [[0, 0, 0]; STATION_RING_LED_COUNT]
        };
        // While editing key actions the ring is only context, so keep it quiet behind the keys.
        let ring_fade = if editing_actions && preview_frame.is_none() {
            0.35
        } else {
            1.0
        };
        let any_ring_lit = ring_leds.iter().any(|rgb| *rgb != [0, 0, 0]) && level > 0.0;
        if let Some(first_lit) = ring_leds.iter().find(|rgb| **rgb != [0, 0, 0])
            && any_ring_lit
        {
            widgets::glow(
                &painter,
                knob_c,
                knob_r * 1.45,
                theme::alpha(lit(*first_lit, level), 0.26 * level.max(0.3) * ring_fade),
            );
        }
        painter.circle_filled(knob_c, knob_r * 1.14, Color32::from_rgb(24, 24, 31));
        painter.circle_filled(
            knob_c,
            knob_r * 0.82,
            mix(Color32::from_rgb(30, 30, 39), theme::HOVER, hover * 0.6),
        );
        painter.circle_stroke(
            knob_c,
            knob_r * 0.82,
            Stroke::new(1.0_f32, Color32::from_rgb(52, 52, 65)),
        );
        let dot = (knob_r * 0.06).clamp(3.0, 6.0);
        for (i, rgb) in ring_leds.iter().enumerate() {
            // Same layout as the station: LED 0 at the bottom (6 o'clock), then clockwise.
            let frac = i as f32 / STATION_RING_LED_COUNT as f32;
            let angle = frac * std::f32::consts::TAU + std::f32::consts::FRAC_PI_2;
            let p = knob_c + Vec2::angled(angle) * knob_r * 0.98;
            let on = *rgb != [0, 0, 0] && level > 0.0;
            let color = if on {
                mix(UNLIT, lit(*rgb, level), ring_fade)
            } else {
                UNLIT
            };
            if on {
                widgets::glow(&painter, p, dot * 2.6, theme::alpha(color, 0.5 * ring_fade));
            }
            painter.circle_filled(p, dot, color);
            if on {
                painter.circle_filled(p, dot * 0.5, mix(color, Color32::WHITE, 0.55 * level));
            }
        }
        painter.circle_stroke(
            knob_c,
            knob_r * 1.22,
            Stroke::new(2.0_f32, theme::alpha(theme::TEXT, sel)),
        );
        let (value, caption) = if let Some(ref preview) = active_preview {
            knob_caption(preview.cue)
        } else {
            match (self.state.playback_volume, self.state.playback_muted) {
                (_, Some(true)) => ("Muted".to_owned(), "Volume"),
                (Some(_), _) => (format!("{:.0}%", self.volume.value), "Volume"),
                _ => ("Volume".to_owned(), "Knob"),
            }
        };
        painter.text(
            knob_c - Vec2::new(0.0, 8.0),
            Align2::CENTER_CENTER,
            value,
            theme::strong((knob_r * 0.25).clamp(14.0, 22.0)),
            theme::TEXT,
        );
        painter.text(
            knob_c + Vec2::new(0.0, 15.0),
            Align2::CENTER_CENTER,
            caption,
            theme::body(11.5),
            theme::TEXT_MUTED,
        );

        let steady_audio = self.state.live_microphone().map(|mic| ConfirmedAudioIndicators {
            mic_muted: mic.muted,
            sidetone_enabled: mic.settings.monitoring,
        });
        let effective_buttons = if let Some(pf) = preview_frame {
            pf.buttons
        } else {
            compose_button_colors(&lights, keys, steady_audio, None)
        };

        let display_buttons = self.effective_button_table();

        let gap = 12.0;
        let left = stage.left() + stage.width() * 0.5;
        let w = ((stage.right() - 22.0 - left) - gap * 2.0) / 3.0;
        let h = w.min((stage.height() - 80.0 - gap) / 2.0).min(116.0);
        let top = stage.center().y + 4.0 - h - gap * 0.5;
        for (i, (factory_glyph, name)) in BUTTONS.iter().enumerate() {
            let key_num = (i + 1) as u8;
            // Each key shows what its tap does, as an icon and a short name.
            let tap = display_buttons
                .as_ref()
                .and_then(|t| t.get(key_num, crate::buttons::StationGesture::Tap))
                .map(|r| r.action());
            let (glyph, mark, face_label) = match tap {
                Some(action) => {
                    let v = super::actions::action_visual(action);
                    let glyph = if v.glyph.is_empty() { icon::KEYBOARD } else { v.glyph };
                    (glyph, v.mark, v.short)
                }
                None => (*factory_glyph, widgets::Mark::None, (*name).to_owned()),
            };
            let key_has_draft = self.button_draft.as_ref().is_some_and(|draft| {
                confirmed_buttons.as_ref().is_some_and(|conf| {
                    STANDARD_GESTURES
                        .into_iter()
                        .any(|g| draft.get(key_num, g) != conf.get(key_num, g))
                })
            });
            let r = Rect::from_min_size(
                Pos2::new(
                    left + (i % 3) as f32 * (w + gap),
                    top + (i / 3) as f32 * (h + gap),
                ),
                Vec2::new(w, h),
            );
            let resp = ui.interact(r, ui.id().with(("zone-button", i)), Sense::click());
            let selected = self.zone == Zone::Button(i);
            resp.widget_info(|| {
                WidgetInfo::selected(
                    WidgetType::RadioButton,
                    ui.is_enabled(),
                    selected,
                    format!("{name} button"),
                )
            });
            if resp.clicked() {
                self.zone = Zone::Button(i);
                self.confirm_restore_buttons = false;
                if self.station_tab == StationTab::Alerts {
                    self.station_tab = StationTab::Light;
                }
            }
            let sel = ui.ctx().animate_bool_responsive(resp.id, selected);
            let hover = ui
                .ctx()
                .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
            let rgb = effective_buttons[i];
            let on = rgb != [0, 0, 0] && level > 0.0;
            // Keys dim with the brightness slider, exactly like the station does it.
            let shown = dim_key_srgb(rgb, (level * 100.0).round() as u8);
            let color = if on { lit_key(shown) } else { UNLIT };
            if on {
                painter.add(
                    RectShape::filled(
                        r.shrink(4.0),
                        CornerRadius::same(14),
                        theme::alpha(color, 0.5 * level.max(0.25)),
                    )
                    .with_blur_width(22.0),
                );
            }
            let base = mix(Color32::from_rgb(25, 25, 33), theme::HOVER, hover * 0.6);
            painter.rect_filled(
                r,
                CornerRadius::same(14),
                if on { mix(base, color, 0.14) } else { base },
            );
            painter.rect_stroke(
                r.expand(4.0 * sel),
                CornerRadius::same(17),
                Stroke::new(2.0_f32, theme::alpha(theme::TEXT, sel)),
                StrokeKind::Outside,
            );
            painter.text(
                r.left_top() + Vec2::new(8.0, 8.0),
                Align2::LEFT_TOP,
                key_num.to_string(),
                theme::body(10.0),
                theme::TEXT_MUTED,
            );
            if key_has_draft {
                painter.circle_filled(r.right_top() + Vec2::new(-10.0, 10.0), 3.5, theme::AMBER);
            }
            painter.text(
                r.center() - Vec2::new(0.0, 9.0),
                Align2::CENTER_CENTER,
                glyph,
                theme::icons(19.0),
                if on { color } else { theme::TEXT_MUTED },
            );
            widgets::paint_mark(&painter, r.center() + Vec2::new(11.0, -18.0), mark);
            let label = widgets::elided(
                ui,
                &face_label,
                theme::body(11.5),
                mix(theme::TEXT_SOFT, theme::TEXT, sel),
                r.width() - 10.0,
            );
            painter.galley(
                r.center() + Vec2::new(-label.size().x * 0.5, 16.0 - label.size().y * 0.5),
                label,
                theme::TEXT,
            );
            let cue_key = match active_preview.as_ref().map(|p| p.cue) {
                Some(CueEvent::MicMuted) => keys.mic_mute.map(|k| (k, COLOR_MIC_MUTE)),
                Some(CueEvent::SidetoneEnabled) => keys.sidetone.map(|k| (k, COLOR_SIDETONE)),
                _ => None,
            };
            if let Some((key, c)) = cue_key
                && key == i
            {
                let pulse = if self.reduced_motion {
                    1.0
                } else {
                    0.55 + 0.45 * (self.now as f32 * 6.0).sin().abs()
                };
                painter.rect_stroke(
                    r.expand(5.0),
                    CornerRadius::same(18),
                    Stroke::new(3.0_f32, theme::alpha(Color32::from_rgb(c[0], c[1], c[2]), pulse)),
                    StrokeKind::Outside,
                );
            }
            widgets::focus_ring(ui, &resp, r, 14);
        }
        widgets::focus_ring(ui, &knob, knob.rect.shrink(knob_r * 0.04), 255);
    }

    /// Hint above the picture while editing key actions.
    fn action_banner(&self) -> Option<(String, Color32)> {
        if self.has_button_draft_changes() {
            return Some(("Click Apply to save to the station".to_owned(), theme::AMBER));
        }
        if !self.station_connected() {
            return Some((
                "Connect the base station to change keys".to_owned(),
                theme::TEXT_MUTED,
            ));
        }
        match hardware_remap_status(self.state.mcu_fw) {
            HardwareRemapStatus::UnsupportedFirmware { .. } => Some((
                "This station's firmware can't change keys".to_owned(),
                theme::AMBER,
            )),
            HardwareRemapStatus::StationDisconnected => Some((
                "Connect the base station to change keys".to_owned(),
                theme::TEXT_MUTED,
            )),
            HardwareRemapStatus::Supported if self.confirmed_button_table().is_some() => None,
            HardwareRemapStatus::Supported if self.state.station_buttons.is_none() => Some((
                "Restart the background service to change keys".to_owned(),
                theme::AMBER,
            )),
            HardwareRemapStatus::Supported => Some((
                "Couldn't read the station keys".to_owned(),
                theme::AMBER,
            )),
        }
    }

    fn draw_inspector(&mut self, ui: &mut Ui) {
        let tabs_rect = ui
            .allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover())
            .0;
        let items = [
            (icon::LIGHT, "Light"),
            (icon::TOUCH, "Action"),
            (icon::BELL, "Alerts"),
        ];
        let selected = self.station_tab as usize;
        if let Some(idx) = widgets::segmented(ui, tabs_rect, "station-tabs", &items, selected) {
            self.station_tab = match idx {
                0 => StationTab::Light,
                1 => StationTab::Action,
                _ => StationTab::Alerts,
            };
            self.confirm_restore_buttons = false;
        }
        ui.add_space(12.0);
        match self.station_tab {
            StationTab::Light => self.draw_light_tab(ui),
            StationTab::Action => self.draw_action_tab(ui),
            StationTab::Alerts => self.draw_alerts_tab(ui),
        }
    }

    fn draw_light_tab(&mut self, ui: &mut Ui) {
        let mode = self.state.config.lighting.mode();
        if mode == StationLightingMode::Normal {
            match self.zone {
                Zone::Knob => self.draw_knob_light(ui),
                Zone::Button(i) => self.draw_key_light(ui, i.min(STATION_BUTTON_COUNT - 1)),
            }
            return;
        }
        let (glyph, title, detail) = if mode == StationLightingMode::Stealth {
            (
                icon::MOON,
                "Stealth",
                "Stays dark. Lights up briefly for your alerts.",
            )
        } else {
            (icon::POWER, "Lights off", "The station stays dark.")
        };
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(glyph)
                    .font(theme::icons(40.0))
                    .color(theme::TEXT_MUTED),
            );
            ui.add_space(8.0);
            widgets::heading(ui, title);
            widgets::note(ui, detail);
            ui.add_space(12.0);
            if widgets::button(ui, Some(icon::LIGHT), "Turn lights on", Kind::Primary).clicked() {
                self.state.config.lighting.set_normal_mode();
            }
            if mode == StationLightingMode::Stealth {
                ui.add_space(4.0);
                if widgets::button(ui, Some(icon::BELL), "Choose alerts", Kind::Quiet).clicked() {
                    self.station_tab = StationTab::Alerts;
                }
            }
        });
    }

    fn draw_knob_light(&mut self, ui: &mut Ui) {
        let time = self.clock();
        let lights = &mut self.state.config.lighting;
        if widgets::switch_row(ui, "Ring light", None, lights.ring_enabled, |_| {}) {
            lights.ring_enabled = !lights.ring_enabled;
        }
        ui.add_space(6.0);
        ui.add_enabled_ui(lights.ring_enabled, |ui| {
            let size = Vec2::new((ui.available_width() - 8.0) / 2.0, 52.0);
            egui::Grid::new("effects")
                .spacing(Vec2::splat(8.0))
                .show(ui, |ui| {
                    for (n, (mode, label)) in EFFECTS.iter().enumerate() {
                        if effect_tile(
                            ui,
                            size,
                            label,
                            *mode,
                            lights.ring_color,
                            time,
                            lights.ring_mode == *mode,
                        ) {
                            lights.ring_mode = *mode;
                        }
                        if n % 2 == 1 {
                            ui.end_row();
                        }
                    }
                });
            ui.add_space(10.0);
            if matches!(
                lights.ring_mode,
                RingLightMode::Solid | RingLightMode::Breathing
            ) {
                widgets::color_choice(ui, &mut lights.ring_color);
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if widgets::button(ui, Some(icon::RESTORE), "Reset ring", Kind::Quiet).clicked() {
                self.state.config.lighting.restore_knob_defaults();
                self.toast_undo("Ring light reset");
            }
        });
    }

    fn draw_key_light(&mut self, ui: &mut Ui, i: usize) {
        let lights = &mut self.state.config.lighting;
        let on = lights.is_button_on(i);
        if widgets::switch_row(ui, &format!("Key {} light", i + 1), None, on, |_| {}) {
            lights.set_button_on(i, !on);
        }
        ui.add_space(6.0);
        ui.add_enabled_ui(on, |ui| {
            widgets::color_choice(ui, &mut lights.button_colors[i]);
        });

        ui.add_space(12.0);
        widgets::section(ui, "All keys");
        let mut message = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            if widgets::button(ui, Some(icon::COPY), "Same color", Kind::Quiet)
                .on_hover_text("Give every key this color")
                .clicked()
            {
                lights.button_colors = [lights.button_colors[i]; STATION_BUTTON_COUNT];
                message = Some("Color copied to all keys");
            }
            if widgets::button(ui, Some(icon::VOLUME), "Ring color", Kind::Quiet)
                .on_hover_text("Give every key the ring's color")
                .clicked()
            {
                lights.button_colors = [lights.ring_color; STATION_BUTTON_COUNT];
                message = Some("Keys now match the ring");
            }
            let any_on = (0..STATION_BUTTON_COUNT).any(|b| lights.is_button_on(b));
            let label = if any_on { "All off" } else { "All on" };
            if widgets::button(ui, Some(icon::POWER), label, Kind::Quiet).clicked() {
                lights.buttons_enabled = true;
                lights.button_enabled = [!any_on; STATION_BUTTON_COUNT];
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if widgets::button(ui, Some(icon::RESTORE), "Reset keys", Kind::Quiet).clicked() {
                self.state.config.lighting.restore_button_defaults();
                message = Some("Key lights reset");
            }
        });
        if let Some(message) = message {
            self.toast_undo(message);
        }
    }

    fn draw_alerts_tab(&mut self, ui: &mut Ui) {
        let mode = self.state.config.lighting.mode();
        let cues_allowed = mode != StationLightingMode::Off;
        let can_steady =
            mode == StationLightingMode::Normal && self.state.config.lighting.brightness > 0;
        let active_cue = self.preview_cue.as_ref().map(|p| p.cue);
        let slot = self.state.config.onboard_slot;
        let slot_color = self.state.config.slot_color(slot);
        let ring_color = self.state.config.lighting.ring_color;
        let names = self.confirmed_button_table();
        let keys = StatusKeys::resolve(&self.state.config.lighting.indicators, names.as_ref());
        let face = |key: u8| {
            names
                .as_ref()
                .map(|t| t.button_face_label(key))
                .unwrap_or_else(|| BUTTONS[key as usize - 1].1.to_owned())
        };
        let key_tip = |key: Option<usize>, color: &str| match key {
            Some(k) => format!("Key {} turns {color}", k + 1),
            None => "Pick its key under Status keys".to_owned(),
        };
        let mic_tip = key_tip(keys.mic_mute, "red");
        let sidetone_tip = key_tip(keys.sidetone, "purple");
        let samples = [
            CueEvent::Volume {
                percent: self.state.playback_volume.unwrap_or(60).min(100),
            },
            CueEvent::MicMuted,
            CueEvent::SidetoneEnabled,
            CueEvent::ChatMix {
                raw: self
                    .state
                    .chat_mix_level
                    .filter(|&raw| raw != crate::protocol::CHAT_MIX_CENTER)
                    .unwrap_or(131),
            },
            CueEvent::ProfileSelected {
                slot,
                color: slot_color,
            },
            CueEvent::LowBattery { percent: 12 },
            CueEvent::RfDisconnect,
            CueEvent::ChargingComplete,
        ];
        let mut more_alerts = self.more_alerts;
        let rgb = |c: [u8; 3]| Color32::from_rgb(c[0], c[1], c[2]);
        let mut preview: Option<Option<CueEvent>> = None;
        // One row per alert: what it looks like, a preview button and the on/off switch.
        let mut row = |ui: &mut Ui, glyph: &str, tint: Color32, label: &str, tip: &str, on: bool, cue: CueEvent| {
            widgets::icon_switch_row(ui, glyph, tint, label, tip, on, |ui| {
                let playing = active_cue == Some(cue);
                if widgets::small_icon_button(
                    ui,
                    if playing { icon::STOP } else { icon::PLAY },
                    &format!("Preview {label}"),
                    true,
                    playing,
                ) {
                    preview = Some((!playing).then_some(cue));
                }
            })
        };

        egui::ScrollArea::vertical()
            .id_salt("station-alerts")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let lights = &mut self.state.config.lighting;
                let volume_on = match mode {
                    StationLightingMode::Normal => lights.indicators.volume,
                    StationLightingMode::Stealth | StationLightingMode::Off => {
                        lights.volume_display
                    }
                };
                if row(
                    ui,
                    icon::VOLUME,
                    rgb(ring_color),
                    "Volume changes",
                    "The ring shows the new volume",
                    volume_on,
                    samples[0],
                ) {
                    match mode {
                        StationLightingMode::Normal => lights.indicators.volume = !volume_on,
                        StationLightingMode::Stealth | StationLightingMode::Off => {
                            lights.volume_display = !volume_on;
                        }
                    }
                }
                ui.add_enabled_ui(cues_allowed, |ui| {
                    let ind = &mut lights.indicators;
                    let rows: [(&str, Color32, &str, &str, &mut bool, CueEvent); 3] = [
                        (icon::MIC_OFF, rgb(COLOR_MIC_MUTE), "Mic is muted", &mic_tip, &mut ind.mic_mute, samples[1]),
                        (icon::BATTERY_LOW, rgb(COLOR_LOW_BATTERY), "Battery is low", "Amber pulse below 15%", &mut ind.low_battery, samples[5]),
                        (icon::WIRELESS, rgb(COLOR_RF_DISCONNECT), "Headset disconnects", "Red pulse when the wireless link drops", &mut ind.rf_disconnect, samples[6]),
                    ];
                    for (glyph, tint, label, tip, flag, cue) in rows {
                        if row(ui, glyph, tint, label, tip, *flag, cue) {
                            *flag = !*flag;
                        }
                    }
                });

                // The less common alerts fold away under one row.
                let ind = &mut lights.indicators;
                let hidden_on = [ind.sidetone, ind.chat_mix, ind.profile_switch, ind.charging_complete]
                    .into_iter()
                    .filter(|on| *on)
                    .count();
                if more_alerts_row(ui, more_alerts, hidden_on) {
                    more_alerts = !more_alerts;
                }
                if more_alerts {
                    ui.add_enabled_ui(cues_allowed, |ui| {
                        let rows: [(&str, Color32, &str, &str, &mut bool, CueEvent); 4] = [
                            (icon::HEADSET, rgb(COLOR_SIDETONE), "Sidetone is on", &sidetone_tip, &mut ind.sidetone, samples[2]),
                            (icon::GAME, rgb(COLOR_MIX_GAME), "Game/Chat mix changes", "The ring shows the balance", &mut ind.chat_mix, samples[3]),
                            (icon::EQUALIZER, rgb(slot_color), "EQ slot changes", "The ring flashes the slot color", &mut ind.profile_switch, samples[4]),
                            (icon::BATTERY_CHARGED, rgb(COLOR_CHARGING_COMPLETE), "Charging finishes", "Green glow at 100%", &mut ind.charging_complete, samples[7]),
                        ];
                        for (glyph, tint, label, tip, flag, cue) in rows {
                            if row(ui, glyph, tint, label, tip, *flag, cue) {
                                *flag = !*flag;
                            }
                        }
                    });
                }
                if !cues_allowed {
                    widgets::note(ui, "Alerts need the lights On or in Stealth.");
                }

                ui.add_space(10.0);
                widgets::section(ui, "Status keys");
                ui.add_enabled_ui(can_steady, |ui| {
                    let steady_on = can_steady && lights.indicators.steady_in_normal;
                    if widgets::switch_row(ui, "Keep them lit", None, steady_on, |_| {}) {
                        lights.indicators.steady_in_normal = !lights.indicators.steady_in_normal;
                    }
                });
                ui.add_enabled_ui(cues_allowed, |ui| {
                    for (alert, glyph, tint, aria, tip, resolved) in [
                        (StatusAlert::MicMute, icon::MIC_OFF, rgb(COLOR_MIC_MUTE), "Mic mute indicator", "Key that turns red when the mic is muted", keys.mic_mute),
                        (StatusAlert::Sidetone, icon::HEADSET, rgb(COLOR_SIDETONE), "Sidetone indicator", "Key that turns purple when sidetone is on", keys.sidetone),
                    ] {
                        // `None`: Auto, the key follows the station's key actions.
                        let setting = status_key_setting(alert, &lights.indicators, names.as_ref());
                        let mut picked = None;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let (r, resp) =
                                ui.allocate_exact_size(Vec2::new(40.0, 28.0), Sense::hover());
                            widgets::icon_badge(ui.painter(), r.left_center() + Vec2::new(14.0, 0.0), glyph, tint);
                            resp.on_hover_text(tip);
                            let auto = ui.scope(|ui| {
                                widgets::chip(ui, "Auto", &format!("{aria}: Auto"), true, setting.is_none())
                            });
                            if auto.inner {
                                picked = Some(AUTO_STATUS_KEY);
                            }
                            auto.response.on_hover_text(match resolved {
                                Some(k) => format!("Follows the station keys, now Key {}: {}", k + 1, face(k as u8 + 1)),
                                None => "Follows the station keys, none fits now".to_owned(),
                            });
                            for k in 1..=STATION_BUTTON_COUNT as u8 {
                                let resp = ui.scope(|ui| {
                                    widgets::chip(
                                        ui,
                                        &k.to_string(),
                                        &format!("{aria} on Key {k}"),
                                        true,
                                        setting == Some(k),
                                    )
                                });
                                if resp.inner {
                                    picked = Some(k);
                                }
                                resp.response.on_hover_text(format!("Key {k}: {}", face(k)));
                            }
                        });
                        if let Some(key) = picked {
                            match alert {
                                StatusAlert::MicMute => lights.indicators.choose_mic_mute_key(key),
                                StatusAlert::Sidetone => lights.indicators.choose_sidetone_key(key),
                            }
                        }
                    }
                });
            });
        self.more_alerts = more_alerts;
        if let Some(next) = preview {
            match next {
                Some(cue) => self.preview_on_station(cue),
                None => self.preview_cue = None,
            }
        }
    }

    /// True while the picture shows a moving light effect.
    pub(super) fn lighting_is_moving(lights: &StationLightingConfig) -> bool {
        lights.mode() == StationLightingMode::Normal && lights.ring_enabled && lights.brightness > 0
    }

}

/// Row that shows or hides the less common alerts; `on` counts the hidden ones switched on.
/// Returns true when clicked.
fn more_alerts_row(ui: &mut Ui, open: bool, on: usize) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), "More alerts"));
    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    let turn = ui.ctx().animate_bool_responsive(resp.id.with("open"), open);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), theme::alpha(theme::HOVER, hover));
    // A chevron that points right while closed and turns to point down when open.
    let center = Pos2::new(rect.left() + 14.0, rect.center().y);
    let rot = egui::emath::Rot2::from_angle(turn * std::f32::consts::FRAC_PI_2);
    let [a, b, c] = [Vec2::new(-2.0, -4.5), Vec2::new(2.5, 0.0), Vec2::new(-2.0, 4.5)]
        .map(|v| center + rot * v);
    let stroke = Stroke::new(1.6_f32, theme::TEXT_SOFT);
    painter.line_segment([a, b], stroke);
    painter.line_segment([b, c], stroke);
    painter.text(
        Pos2::new(rect.left() + 30.0, rect.center().y),
        Align2::LEFT_CENTER,
        "More alerts",
        theme::strong(13.0),
        theme::TEXT,
    );
    if on > 0 {
        painter.text(
            Pos2::new(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            format!("{on} on"),
            theme::body(12.0),
            theme::TEXT_MUTED,
        );
    }
    widgets::focus_ring(ui, &resp, rect, 8);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Big value and caption shown in the knob while a cue plays.
fn knob_caption(cue: CueEvent) -> (String, &'static str) {
    match cue {
        CueEvent::Volume { percent } => (format!("{percent}%"), "Volume"),
        CueEvent::ChatMix { raw } => match crate::protocol::chat_mix_raw_to_step(raw) {
            Ok(0) => ("Center".to_owned(), "Game/Chat mix"),
            Ok(s) if s < 0 => (format!("Game {s}"), "Game/Chat mix"),
            Ok(s) => (format!("Chat +{s}"), "Game/Chat mix"),
            Err(_) => ("Mix".to_owned(), "Game/Chat mix"),
        },
        CueEvent::ProfileSelected { slot, .. } => (format!("Slot {slot}"), "EQ slot"),
        CueEvent::BatteryCheck { percent } => (format!("{percent}%"), "Battery"),
        CueEvent::LowBattery { percent } => (format!("{percent}%"), "Low battery"),
        CueEvent::RfDisconnect => ("Lost".to_owned(), "Headset link"),
        CueEvent::ChargingComplete => ("100%".to_owned(), "Charged"),
        CueEvent::MicMuted => ("Muted".to_owned(), "Mic"),
        CueEvent::SidetoneEnabled => ("On".to_owned(), "Sidetone"),
    }
}

#[allow(clippy::too_many_arguments)]
fn effect_tile(
    ui: &mut Ui,
    size: Vec2,
    label: &str,
    mode: RingLightMode,
    color: [u8; 3],
    time: f32,
    selected: bool,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::RadioButton,
            ui.is_enabled(),
            selected,
            format!("Effect {label}"),
        )
    });
    let sel = ui.ctx().animate_bool_responsive(resp.id, selected);
    let hover = ui
        .ctx()
        .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
    widgets::tile_background(ui, rect, sel, hover);
    // Each tile plays its own effect.
    let c = Pos2::new(rect.left() + 26.0, rect.center().y);
    for i in 0..12 {
        let frac = i as f32 / 12.0;
        let rgb = ring_color(mode, color, frac, time);
        ui.painter().circle_filled(
            c + Vec2::angled(frac * std::f32::consts::TAU) * 11.0,
            2.0,
            Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
        );
    }
    ui.painter().text(
        Pos2::new(rect.left() + 48.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::strong(12.5),
        theme::TEXT,
    );
    widgets::focus_ring(ui, &resp, rect, 12);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
        && !selected
}

fn ring_color(mode: RingLightMode, color: [u8; 3], frac: f32, time: f32) -> [u8; 3] {
    match mode {
        RingLightMode::Solid => color,
        RingLightMode::Breathing => {
            let b = 0.2 + 0.8 * (0.5 + 0.5 * (time * 2.5).sin());
            color.map(|c| (c as f32 * b) as u8)
        }
        RingLightMode::Wave => hue((frac - time * 0.4).rem_euclid(1.0)),
        RingLightMode::ColorCycle => hue((time * 0.2).rem_euclid(1.0)),
    }
}

fn hue(h: f32) -> [u8; 3] {
    egui::ecolor::Hsva::new(h, 0.95, 1.0, 1.0).to_srgb()
}

/// Ring LED color on screen. The ring dims in hardware, so the picture dims it the same way,
/// keeping a floor so a dim ring never looks switched off.
fn lit(rgb: [u8; 3], level: f32) -> Color32 {
    let b = 0.3 + 0.7 * level.clamp(0.0, 1.0).powf(1.0 / 2.2);
    let c = rgb.map(|v| (v as f32 * b).round() as u8);
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Key color on screen after `dim_key_srgb`, kept just visible against the dark key cap.
fn lit_key(rgb: [u8; 3]) -> Color32 {
    mix(UNLIT, Color32::from_rgb(rgb[0], rgb[1], rgb[2]), 0.9)
}

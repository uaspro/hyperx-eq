//! Lights page: permanent station colors/effects, Smart RGB & Stealth indicator controls,
//! and an interactive local preview that never alters saved lighting or writes to hardware.

use super::theme::{self, icon, mix};
use super::widgets::{self, Kind};
use super::{StudioApp, WorkerCommand};
use crate::config::{RingLightMode, StationLightingConfig, StationLightingMode};
use crate::indicators::{
    ConfirmedAudioIndicators, CueEvent, CueKind, allows_cue, compose_button_colors,
    render_preview_srgb,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LightsTab {
    Effects,
    Indicators,
    Preview,
}

/// Interactive local preview shown on the station graphic without touching config or hardware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalPreview {
    cue: Option<CueEvent>,
    label: String,
    started_at_ms: u64,
    playback_mute_only: bool,
}

impl LocalPreview {
    fn from_cue(cue: CueEvent, now_secs: f64) -> Self {
        Self {
            label: cue.label(),
            cue: Some(cue),
            started_at_ms: (now_secs.max(0.0) * 1000.0) as u64,
            playback_mute_only: false,
        }
    }

    fn playback_mute(now_secs: f64) -> Self {
        Self {
            cue: None,
            label: "Playback mute (mic key unchanged)".to_owned(),
            started_at_ms: (now_secs.max(0.0) * 1000.0) as u64,
            playback_mute_only: true,
        }
    }

    pub(super) fn is_animated(&self, lights: &StationLightingConfig, reduced_motion: bool) -> bool {
        if reduced_motion {
            return false;
        }
        self.cue
            .is_some_and(|cue| render_preview_srgb(lights, cue, 0.0, false).animated)
    }

    fn elapsed_secs(&self, now_secs: f64) -> f32 {
        let now_ms = (now_secs.max(0.0) * 1000.0) as u64;
        now_ms.saturating_sub(self.started_at_ms) as f32 / 1000.0
    }
}

const BUTTONS: [(&str, &str); STATION_BUTTON_COUNT] = [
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
    pub(super) fn draw_lighting(&mut self, ui: &mut Ui, rect: Rect) {
        let right = Rect::from_min_max(Pos2::new(rect.right() - INSPECTOR_W, rect.top()), rect.max);
        let left = Rect::from_min_max(rect.min, Pos2::new(right.left() - 16.0, rect.bottom()));
        widgets::card(ui, left, |ui| self.draw_station(ui));
        widgets::card(ui, right, |ui| self.draw_inspector(ui));
    }

    fn draw_station(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        ui.allocate_ui(Vec2::new(full.width(), 34.0), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let on = self.state.config.lighting.mode() == StationLightingMode::Normal;
                if widgets::toggle(ui, on, "Station lights") {
                    if on {
                        self.state.config.lighting.set_all_off_mode();
                    } else {
                        self.state.config.lighting.set_normal_mode();
                    }
                }
                if widgets::icon_button(ui, icon::RESTORE, "Restore default lighting", true)
                    .clicked()
                {
                    self.state.config.lighting.restore_all_defaults();
                    self.preview_cue = None;
                    self.toast_undo("Default lighting restored");
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    widgets::heading(ui, "Station lights");
                    if self.preview_cue.is_some() {
                        mode_badge(ui, "Preview", theme::ACCENT, Color32::from_rgb(54, 22, 32));
                    } else if self.state.config.lighting.mode() == StationLightingMode::Stealth {
                        mode_badge(ui, "Stealth", theme::AMBER, Color32::from_rgb(46, 36, 22));
                    }
                });
            });
        });

        let footer = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - 30.0), full.max);
        let stage = Rect::from_min_max(
            Pos2::new(full.left(), full.top() + 46.0),
            Pos2::new(full.right(), footer.top() - 14.0),
        );
        self.draw_preview(ui, stage);

        let brightness_enabled = self.state.config.lighting.mode() != StationLightingMode::Off
            || self.state.config.lighting.volume_display;
        widgets::area(ui, footer, |ui| {
            if !brightness_enabled {
                ui.disable();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                widgets::section(ui, "Brightness");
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

    fn draw_preview(&mut self, ui: &mut Ui, stage: Rect) {
        let time = self.clock();
        let painter = ui.painter_at(stage);
        painter.rect_filled(stage, CornerRadius::same(14), theme::WELL);

        let lights = self.state.config.lighting.clone();
        let active_preview = self.preview_cue.clone();
        let preview_frame = active_preview.as_ref().map(|p| match p.cue {
            Some(cue) => render_preview_srgb(&lights, cue, p.elapsed_secs(self.now), self.reduced_motion),
            None => {
                let normal_ring = if lights.mode() == StationLightingMode::Normal
                    && lights.ring_enabled
                    && lights.brightness > 0
                {
                    std::array::from_fn(|i| {
                        let frac = i as f32 / STATION_RING_LED_COUNT as f32;
                        ring_color(lights.ring_mode, lights.ring_color, frac, time)
                    })
                } else {
                    [[0, 0, 0]; STATION_RING_LED_COUNT]
                };
                crate::indicators::PreviewFrame {
                    ring: normal_ring,
                    buttons: compose_button_colors(&lights, None, None),
                    brightness: if lights.mode() == StationLightingMode::Normal {
                        lights.brightness
                    } else {
                        0
                    },
                    animated: false,
                }
            }
        });

        let target = if let Some(pf) = preview_frame {
            pf.brightness as f32 / 100.0
        } else if lights.mode() == StationLightingMode::Normal {
            lights.brightness as f32 / 100.0
        } else {
            0.0
        };
        // Fade instead of cutting when the master switch flips.
        let level = if preview_frame.is_some() {
            target
        } else {
            ui.ctx().animate_value_with_time(
                ui.id().with("station-level"),
                target,
                ui.style().animation_time * 2.0,
            )
        };

        // Top preview banner (strictly inside the top 38px margin above the knob and 6 buttons).
        if let Some(ref preview) = active_preview {
            let banner = Rect::from_min_max(
                Pos2::new(stage.left() + 12.0, stage.top() + 8.0),
                Pos2::new(stage.right() - 12.0, stage.top() + 34.0),
            );
            widgets::area(ui, banner, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if compact_chip(ui, "Stop preview", true, false) {
                        self.preview_cue = None;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("Local preview · {}", preview.label))
                                .font(theme::strong(12.0))
                                .color(theme::TEXT_SOFT),
                        );
                    });
                });
            });
        } else if lights.mode() == StationLightingMode::Stealth {
            painter.text(
                Pos2::new(stage.center().x, stage.top() + 20.0),
                Align2::CENTER_CENTER,
                "Stealth · dark between cues (2 s return)",
                theme::body(12.0),
                theme::TEXT_MUTED,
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
            if self.lights_tab == LightsTab::Indicators {
                self.lights_tab = LightsTab::Effects;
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
        let any_ring_lit = ring_leds.iter().any(|rgb| *rgb != [0, 0, 0]) && level > 0.0;
        if let Some(first_lit) = ring_leds.iter().find(|rgb| **rgb != [0, 0, 0])
            && any_ring_lit
        {
            widgets::glow(
                &painter,
                knob_c,
                knob_r * 1.45,
                theme::alpha(lit(*first_lit, level), 0.26 * level.max(0.3)),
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
            let frac = i as f32 / STATION_RING_LED_COUNT as f32;
            let angle = frac * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            let p = knob_c + Vec2::angled(angle) * knob_r * 0.98;
            let on = *rgb != [0, 0, 0] && level > 0.0;
            let color = if on { lit(*rgb, level) } else { UNLIT };
            if on {
                widgets::glow(&painter, p, dot * 2.6, theme::alpha(color, 0.5));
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
            match preview.cue {
                Some(CueEvent::Volume { percent }) => (format!("{percent}%"), "Volume cue"),
                Some(CueEvent::ChatMix { raw }) => match crate::protocol::chat_mix_raw_to_step(raw)
                {
                    Ok(0) => ("Center".to_owned(), "Mix (128)"),
                    Ok(s) if s < 0 => (format!("Game {s}"), "Mix cue"),
                    Ok(s) => (format!("Chat +{s}"), "Mix cue"),
                    Err(_) => ("Mix".to_owned(), "Cue"),
                },
                Some(CueEvent::ProfileSelected { slot, .. }) => {
                    (format!("Slot {slot}"), "Profile flash")
                }
                Some(CueEvent::BatteryCheck { percent }) => (format!("{percent}%"), "Battery"),
                Some(CueEvent::LowBattery { percent }) => (format!("{percent}%"), "Low battery"),
                Some(CueEvent::RfDisconnect) => ("RF lost".to_owned(), "Link cue"),
                Some(CueEvent::ChargingComplete) => ("100%".to_owned(), "Charged"),
                Some(CueEvent::MicMuted) => ("Mic muted".to_owned(), "Input cue"),
                Some(CueEvent::SidetoneEnabled) => ("Sidetone".to_owned(), "Monitor cue"),
                None if preview.playback_mute_only => ("Muted".to_owned(), "Playback only"),
                None => ("Preview".to_owned(), "Local"),
            }
        } else {
            match (self.state.playback_volume, self.state.playback_muted) {
                (_, Some(true)) => ("Muted".to_owned(), "Volume"),
                (Some(_), _) => (format!("{:.0}%", self.volume.value), "Volume"),
                _ => ("Volume".to_owned(), "knob"),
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
            compose_button_colors(&lights, steady_audio, None)
        };

        let gap = 12.0;
        let left = stage.left() + stage.width() * 0.5;
        let w = ((stage.right() - 22.0 - left) - gap * 2.0) / 3.0;
        let h = w.min((stage.height() - 80.0 - gap) / 2.0).min(116.0);
        let top = stage.center().y + 4.0 - h - gap * 0.5;
        for (i, (glyph, name)) in BUTTONS.iter().enumerate() {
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
                if self.lights_tab == LightsTab::Indicators {
                    self.lights_tab = LightsTab::Effects;
                }
            }
            let sel = ui.ctx().animate_bool_responsive(resp.id, selected);
            let hover = ui
                .ctx()
                .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
            let rgb = effective_buttons[i];
            let on = rgb != [0, 0, 0] && level > 0.0;
            let color = if on { lit(rgb, level) } else { UNLIT };
            if on {
                painter.add(
                    RectShape::filled(
                        r.shrink(4.0),
                        CornerRadius::same(14),
                        theme::alpha(color, 0.5),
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
            // Position tag (`K1`..`K6`) stays accurate even if key bindings change later.
            painter.text(
                r.left_top() + Vec2::new(8.0, 8.0),
                Align2::LEFT_TOP,
                format!("K{}", i + 1),
                theme::body(10.0),
                theme::TEXT_MUTED,
            );
            painter.text(
                r.center() - Vec2::new(0.0, 9.0),
                Align2::CENTER_CENTER,
                *glyph,
                theme::icons(19.0),
                if on { color } else { theme::TEXT_MUTED },
            );
            painter.text(
                r.center() + Vec2::new(0.0, 16.0),
                Align2::CENTER_CENTER,
                *name,
                theme::body(11.5),
                mix(theme::TEXT_SOFT, theme::TEXT, sel),
            );
            widgets::focus_ring(ui, &resp, r, 14);
        }
        widgets::focus_ring(ui, &knob, knob.rect.shrink(knob_r * 0.04), 255);
    }

    fn draw_inspector(&mut self, ui: &mut Ui) {
        let tabs_rect = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover()).0;
        let items = [
            (icon::LIGHT, "Effects"),
            (icon::BELL, "Indicators"),
            (icon::PLAY, "Preview"),
        ];
        if let Some(idx) =
            widgets::segmented(ui, tabs_rect, "lights-tabs", &items, self.lights_tab as usize)
        {
            self.lights_tab = match idx {
                0 => LightsTab::Effects,
                1 => LightsTab::Indicators,
                _ => LightsTab::Preview,
            };
        }
        ui.add_space(10.0);

        match self.lights_tab {
            LightsTab::Effects => self.draw_effects_tab(ui),
            LightsTab::Indicators => self.draw_indicators_tab(ui),
            LightsTab::Preview => self.draw_preview_tab(ui),
        }
    }

    fn draw_effects_tab(&mut self, ui: &mut Ui) {
        match self.state.config.lighting.mode() {
            StationLightingMode::Off => {
                widgets::heading(ui, "Lights are off");
                widgets::note(
                    ui,
                    "Turn them on for colors, or use Stealth for brief dark status cues.",
                );
                ui.add_space(6.0);
                if widgets::button(ui, Some(icon::LIGHT), "Turn lights on", Kind::Primary).clicked()
                {
                    self.state.config.lighting.set_normal_mode();
                }
                ui.add_space(14.0);
                let lights = &mut self.state.config.lighting;
                if option_row(ui, "Stealth mode", lights.stealth_mode) {
                    lights.set_stealth_mode();
                }
                widgets::note(
                    ui,
                    "Stay dark between enabled cues and return to darkness after 2 seconds.",
                );
                ui.add_space(10.0);
                if option_row(ui, "Show volume changes", lights.volume_display) {
                    lights.volume_display = !lights.volume_display;
                }
                widgets::note(
                    ui,
                    "The volume ring lights up for 2 seconds when you change the volume.",
                );
            }
            StationLightingMode::Stealth => {
                widgets::heading(ui, "Stealth mode");
                widgets::note(
                    ui,
                    "The station stays dark between enabled cues and returns to darkness after 2 seconds.",
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if widgets::button(ui, Some(icon::LIGHT), "Turn lights on", Kind::Primary)
                        .clicked()
                    {
                        self.state.config.lighting.set_normal_mode();
                    }
                    if widgets::button(ui, None, "All lights off", Kind::Quiet).clicked() {
                        self.state.config.lighting.set_all_off_mode();
                    }
                });
                ui.add_space(14.0);
                let lights = &mut self.state.config.lighting;
                if option_row(ui, "Show volume changes", lights.volume_display) {
                    lights.volume_display = !lights.volume_display;
                }
                widgets::note(
                    ui,
                    "Opt into additional status cues in the Indicators tab without lighting the station at rest.",
                );
                ui.add_space(10.0);
                if widgets::button(ui, Some(icon::BELL), "Configure indicators", Kind::Quiet)
                    .clicked()
                {
                    self.lights_tab = LightsTab::Indicators;
                }
            }
            StationLightingMode::Normal => match self.zone {
                Zone::Knob => self.draw_knob_inspector(ui),
                Zone::Button(i) => self.draw_button_inspector(ui, i.min(STATION_BUTTON_COUNT - 1)),
            },
        }
    }

    fn draw_indicators_tab(&mut self, ui: &mut Ui) {
        let mode = self.state.config.lighting.mode();
        let stealth = mode == StationLightingMode::Stealth;
        let smart_enabled = mode != StationLightingMode::Off;
        let can_steady = mode == StationLightingMode::Normal && self.state.config.lighting.brightness > 0;

        ui.spacing_mut().item_spacing.y = 4.0;
        if compact_option_row(
            ui,
            "Stealth mode",
            stealth,
            "Keep all LEDs dark between enabled cues; return to darkness after 2 seconds.",
        ) {
            if stealth {
                self.state.config.lighting.set_all_off_mode();
            } else {
                self.state.config.lighting.set_stealth_mode();
            }
        }
        ui.add_enabled_ui(can_steady, |ui| {
            let steady_on = can_steady && self.state.config.lighting.indicators.steady_in_normal;
            if compact_option_row(
                ui,
                "Steady mute & sidetone keys",
                steady_on,
                "Hold red/purple key indicators while lights are on. Always off in Stealth.",
            ) {
                self.state.config.lighting.indicators.steady_in_normal =
                    !self.state.config.lighting.indicators.steady_in_normal;
            }
        });

        ui.add_space(4.0);
        let volume_on = match mode {
            StationLightingMode::Normal => self.state.config.lighting.indicators.volume,
            StationLightingMode::Stealth | StationLightingMode::Off => {
                self.state.config.lighting.volume_display
            }
        };
        if compact_option_row(
            ui,
            "Volume ring",
            volume_on,
            "Proportional 21-LED ring in the knob color for 2 seconds on volume changes.",
        ) {
            match mode {
                StationLightingMode::Normal => {
                    self.state.config.lighting.indicators.volume = !volume_on;
                }
                StationLightingMode::Stealth | StationLightingMode::Off => {
                    self.state.config.lighting.volume_display = !volume_on;
                }
            }
        }

        ui.add_enabled_ui(smart_enabled, |ui| {
            let ind = &mut self.state.config.lighting.indicators;
            if compact_option_row(
                ui,
                "Mic mute",
                ind.mic_mute,
                "Red key indicator for confirmed microphone input mute (separate from playback mute).",
            ) {
                ind.mic_mute = !ind.mic_mute;
            }
            if compact_option_row(
                ui,
                "Sidetone",
                ind.sidetone,
                "Purple key indicator while monitoring is active; restores your color when off.",
            ) {
                ind.sidetone = !ind.sidetone;
            }
            if compact_option_row(
                ui,
                "Game/Chat mix",
                ind.chat_mix,
                "Opposing Game and Chat ring segments with a single white center LED at 128.",
            ) {
                ind.chat_mix = !ind.chat_mix;
            }
            if compact_option_row(
                ui,
                "Profile switch",
                ind.profile_switch,
                "Brief ring flash in the selected onboard slot color on confirmed profile changes.",
            ) {
                ind.profile_switch = !ind.profile_switch;
            }
            if compact_option_row(
                ui,
                "Battery check",
                ind.battery_check,
                "Allow showing a proportional green battery ring on demand from the app or tray.",
            ) {
                ind.battery_check = !ind.battery_check;
            }
            if compact_option_row(
                ui,
                "Low battery (<15%)",
                ind.low_battery,
                "Brief amber pulse once when charge drops below 15% while not charging.",
            ) {
                ind.low_battery = !ind.low_battery;
            }
            if compact_option_row(
                ui,
                "RF disconnect",
                ind.rf_disconnect,
                "Short link-loss cue when wireless RF drops while the USB base station stays connected.",
            ) {
                ind.rf_disconnect = !ind.rf_disconnect;
            }
            if compact_option_row(
                ui,
                "Charging complete",
                ind.charging_complete,
                "Brief green cue on a genuine charging transition to 100%.",
            ) {
                ind.charging_complete = !ind.charging_complete;
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Indicator keys:")
                        .font(theme::body(11.5))
                        .color(theme::TEXT_MUTED),
                );
                let mic_key = ind.mic_mute_key.clamp(1, STATION_BUTTON_COUNT as u8);
                if key_cycle_button(
                    ui,
                    &format!("Mic: Key {mic_key}"),
                    "Mic mute indicator key",
                    "Cycle physical key 1–6 used for Mic mute (position-based for remap safety)",
                ) {
                    ind.mic_mute_key = (mic_key % STATION_BUTTON_COUNT as u8) + 1;
                }
                let side_key = ind.sidetone_key.clamp(1, STATION_BUTTON_COUNT as u8);
                if key_cycle_button(
                    ui,
                    &format!("Sidetone: Key {side_key}"),
                    "Sidetone indicator key",
                    "Cycle physical key 1–6 used for Sidetone (position-based for remap safety)",
                ) {
                    ind.sidetone_key = (side_key % STATION_BUTTON_COUNT as u8) + 1;
                }
            });
        });

        let can_check_battery = self.connected()
            && self.state.battery.is_some()
            && allows_cue(&self.state.config.lighting, CueKind::BatteryCheck);
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_enabled_ui(can_check_battery, |ui| {
                let tip = if !allows_cue(&self.state.config.lighting, CueKind::BatteryCheck) {
                    "Enable Battery check (in normal or Stealth mode) to show charge on the station."
                } else if !self.connected() {
                    "Connect the headset to show battery charge on the base station."
                } else {
                    "Briefly display the headset's current battery charge on the station ring."
                };
                if widgets::button(ui, Some(icon::LIGHT), "Show battery on station", Kind::Quiet)
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.send(WorkerCommand::ShowBatteryCue);
                }
            });
        });
    }

    fn draw_preview_tab(&mut self, ui: &mut Ui) {
        widgets::note(
            ui,
            "Test cues locally on the preview. Saved lighting and hardware are never modified.",
        );
        ui.add_space(6.0);
        ui.spacing_mut().item_spacing.y = 6.0;

        let active_cue = self.preview_cue.as_ref().and_then(|p| p.cue);
        let playback_only = self
            .preview_cue
            .as_ref()
            .is_some_and(|p| p.playback_mute_only);

        widgets::section(ui, "Volume ring");
        ui.horizontal(|ui| {
            for (label, pct) in [("Vol 0%", 0u8), ("Vol 50%", 50u8), ("Vol 100%", 100u8)] {
                let cue = CueEvent::Volume { percent: pct };
                if compact_chip(ui, label, true, active_cue == Some(cue)) {
                    self.preview_cue = Some(LocalPreview::from_cue(cue, self.now));
                }
            }
        });

        widgets::section(ui, "Game/Chat mix");
        ui.horizontal(|ui| {
            for (label, raw) in [("Game -5", 123u8), ("Center (128)", 128u8), ("Chat +5", 133u8)] {
                let cue = CueEvent::ChatMix { raw };
                if compact_chip(ui, label, true, active_cue == Some(cue)) {
                    self.preview_cue = Some(LocalPreview::from_cue(cue, self.now));
                }
            }
        });

        widgets::section(ui, "Onboard profile flash");
        ui.horizontal(|ui| {
            for slot in 1u8..=3 {
                let color = self.state.config.slot_color(slot);
                let cue = CueEvent::ProfileSelected { slot, color };
                let label = format!("Slot {slot}");
                if compact_chip(ui, &label, true, active_cue == Some(cue)) {
                    self.preview_cue = Some(LocalPreview::from_cue(cue, self.now));
                }
            }
        });

        widgets::section(ui, "Key indicators");
        ui.horizontal(|ui| {
            if compact_chip(
                ui,
                "Mic mute",
                true,
                active_cue == Some(CueEvent::MicMuted),
            ) {
                self.preview_cue = Some(LocalPreview::from_cue(CueEvent::MicMuted, self.now));
            }
            if compact_chip(ui, "Playback mute", true, playback_only) {
                self.preview_cue = Some(LocalPreview::playback_mute(self.now));
            }
            if compact_chip(
                ui,
                "Sidetone",
                true,
                active_cue == Some(CueEvent::SidetoneEnabled),
            ) {
                self.preview_cue =
                    Some(LocalPreview::from_cue(CueEvent::SidetoneEnabled, self.now));
            }
        });

        widgets::section(ui, "Battery & link");
        let bat_pct = self.state.battery.map_or(64, |b| b.percent);
        ui.horizontal(|ui| {
            let check = CueEvent::BatteryCheck { percent: bat_pct };
            if compact_chip(
                ui,
                &format!("Battery {bat_pct}%"),
                true,
                active_cue == Some(check),
            ) {
                self.preview_cue = Some(LocalPreview::from_cue(check, self.now));
            }
            let low = CueEvent::LowBattery { percent: 12 };
            if compact_chip(ui, "Low battery", true, active_cue == Some(low)) {
                self.preview_cue = Some(LocalPreview::from_cue(low, self.now));
            }
        });
        ui.horizontal(|ui| {
            if compact_chip(
                ui,
                "RF disconnect",
                true,
                active_cue == Some(CueEvent::RfDisconnect),
            ) {
                self.preview_cue = Some(LocalPreview::from_cue(CueEvent::RfDisconnect, self.now));
            }
            if compact_chip(
                ui,
                "Charge full",
                true,
                active_cue == Some(CueEvent::ChargingComplete),
            ) {
                self.preview_cue =
                    Some(LocalPreview::from_cue(CueEvent::ChargingComplete, self.now));
            }
        });

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_enabled_ui(self.preview_cue.is_some(), |ui| {
                if widgets::button(ui, Some(icon::CLOSE), "Clear preview", Kind::Quiet).clicked() {
                    self.preview_cue = None;
                }
            });
        });
    }

    fn draw_knob_inspector(&mut self, ui: &mut Ui) {
        let time = self.clock();
        let lights = &mut self.state.config.lighting;
        if title_row(ui, "Volume knob", lights.ring_enabled) {
            lights.ring_enabled = !lights.ring_enabled;
        }
        ui.add_space(8.0);
        ui.add_enabled_ui(lights.ring_enabled, |ui| {
            widgets::section(ui, "Effect");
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
            ui.add_space(8.0);
            widgets::section(ui, "Color");
            if matches!(
                lights.ring_mode,
                RingLightMode::Solid | RingLightMode::Breathing
            ) {
                widgets::color_choice(ui, &mut lights.ring_color);
            } else {
                widgets::note(ui, "This effect runs through all colors.");
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if widgets::button(ui, Some(icon::RESTORE), "Reset knob", Kind::Quiet).clicked() {
                self.state.config.lighting.restore_knob_defaults();
                self.toast_undo("Knob lighting reset");
            }
        });
    }

    fn draw_button_inspector(&mut self, ui: &mut Ui, i: usize) {
        let lights = &mut self.state.config.lighting;
        let on = lights.is_button_on(i);
        if title_row(ui, BUTTONS[i].1, on) {
            lights.set_button_on(i, !on);
        }
        ui.add_space(8.0);
        ui.add_enabled_ui(on, |ui| {
            widgets::section(ui, "Color");
            widgets::color_choice(ui, &mut lights.button_colors[i]);
        });

        ui.add_space(10.0);
        widgets::section(ui, "All buttons");
        let mut message = None;
        if widgets::button(ui, Some(icon::COPY), "Use this color on all", Kind::Quiet).clicked() {
            lights.button_colors = [lights.button_colors[i]; STATION_BUTTON_COUNT];
            message = Some("Color copied to all buttons");
        }
        if widgets::button(ui, Some(icon::VOLUME), "Match the knob color", Kind::Quiet).clicked() {
            lights.button_colors = [lights.ring_color; STATION_BUTTON_COUNT];
            message = Some("Buttons now match the knob");
        }
        let any_on = (0..STATION_BUTTON_COUNT).any(|b| lights.is_button_on(b));
        let label = if any_on {
            "Turn all buttons off"
        } else {
            "Turn all buttons on"
        };
        if widgets::button(ui, Some(icon::LIGHT), label, Kind::Quiet).clicked() {
            lights.buttons_enabled = true;
            lights.button_enabled = [!any_on; STATION_BUTTON_COUNT];
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if widgets::button(ui, Some(icon::RESTORE), "Reset all buttons", Kind::Quiet).clicked()
            {
                self.state.config.lighting.restore_button_defaults();
                message = Some("Button lighting reset");
            }
        });
        if let Some(message) = message {
            self.toast_undo(message);
        }
    }

    /// True while the preview shows a moving light effect.
    pub(super) fn lighting_is_moving(lights: &StationLightingConfig) -> bool {
        lights.mode() == StationLightingMode::Normal && lights.ring_enabled && lights.brightness > 0
    }
}

fn mode_badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::strong(11.0), fg);
    let size = Vec2::new(galley.size().x + 14.0, 20.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(10), bg);
    ui.painter().galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
}

fn title_row(ui: &mut Ui, title: &str, on: bool) -> bool {
    ui.allocate_ui(Vec2::new(ui.available_width(), 32.0), |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let flipped = widgets::toggle(ui, on, title);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                widgets::heading(ui, title);
            });
            flipped
        })
        .inner
    })
    .inner
}

/// A labelled on/off switch inside an inspector section.
fn option_row(ui: &mut Ui, label: &str, on: bool) -> bool {
    ui.allocate_ui(Vec2::new(ui.available_width(), 28.0), |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let flipped = widgets::toggle(ui, on, label);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                widgets::section(ui, label);
            });
            flipped
        })
        .inner
    })
    .inner
}

/// Compact labelled on/off switch row for the Smart RGB Indicators list.
fn compact_option_row(ui: &mut Ui, label: &str, on: bool, tooltip: &str) -> bool {
    ui.allocate_ui(Vec2::new(ui.available_width(), 26.0), |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let flipped = widgets::toggle(ui, on, label);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(label)
                        .font(theme::strong(12.5))
                        .color(if ui.is_enabled() {
                            theme::TEXT_SOFT
                        } else {
                            theme::TEXT_MUTED
                        }),
                )
                .on_hover_text(tooltip);
            });
            flipped
        })
        .inner
    })
    .inner
}

fn key_cycle_button(ui: &mut Ui, display: &str, accessible: &str, tooltip: &str) -> bool {
    let text = ui
        .painter()
        .layout_no_wrap(display.to_owned(), theme::strong(11.5), theme::TEXT);
    let size = Vec2::new(text.size().x + 14.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), accessible));
    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(8),
        mix(theme::RAISED, theme::HOVER, hover),
    );
    ui.painter().galley(
        Pos2::new(
            rect.center().x - text.size().x * 0.5,
            rect.center().y - text.size().y * 0.5,
        ),
        text,
        theme::TEXT,
    );
    widgets::focus_ring(ui, &resp, rect, 8);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
        .clicked()
}

fn compact_chip(ui: &mut Ui, label: &str, enabled: bool, active: bool) -> bool {
    ui.add_enabled_ui(enabled, |ui| {
        let fg = if active { Color32::WHITE } else { theme::TEXT };
        let text = ui
            .painter()
            .layout_no_wrap(label.to_owned(), theme::strong(11.5), fg);
        let size = Vec2::new(text.size().x + 16.0, 26.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
        let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
        let fill = if active {
            mix(theme::ACCENT_FILL, theme::ACCENT, hover)
        } else {
            mix(theme::RAISED, theme::HOVER, hover)
        };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        ui.painter().galley(
            Pos2::new(
                rect.center().x - text.size().x * 0.5,
                rect.center().y - text.size().y * 0.5,
            ),
            text,
            fg,
        );
        widgets::focus_ring(ui, &resp, rect, 8);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    })
    .inner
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
        WidgetInfo::selected(WidgetType::RadioButton, ui.is_enabled(), selected, label)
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

/// LED color on screen; dim levels stay visible so the preview never looks switched off.
fn lit(rgb: [u8; 3], level: f32) -> Color32 {
    let b = 0.4 + 0.6 * level.clamp(0.0, 1.0).sqrt();
    let c = rgb.map(|v| (v as f32 * b).round() as u8);
    Color32::from_rgb(c[0], c[1], c[2])
}

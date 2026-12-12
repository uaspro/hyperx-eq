//! Lights page: pick the knob or a button on the live station preview, then change it on the right.

use super::StudioApp;
use super::theme::{self, icon, mix};
use super::widgets::{self, Kind};
use crate::config::{RingLightMode, StationLightingConfig};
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
const INSPECTOR_W: f32 = 320.0;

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
                let on = self.state.config.lighting.all_lights_enabled;
                if widgets::toggle(ui, on, "Station lights") {
                    self.state.config.lighting.all_lights_enabled = !on;
                }
                if widgets::icon_button(ui, icon::RESTORE, "Restore default lighting", true)
                    .clicked()
                {
                    self.state.config.lighting.restore_all_defaults();
                    self.toast_undo("Default lighting restored");
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    widgets::heading(ui, "Station lights");
                });
            });
        });

        let footer = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - 30.0), full.max);
        let stage = Rect::from_min_max(
            Pos2::new(full.left(), full.top() + 46.0),
            Pos2::new(full.right(), footer.top() - 14.0),
        );
        self.draw_preview(ui, stage);

        widgets::area(ui, footer, |ui| {
            if !self.state.config.lighting.all_lights_enabled {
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
        let target = if lights.all_lights_enabled {
            lights.brightness as f32 / 100.0
        } else {
            0.0
        };
        // Fade instead of cutting when the master switch flips.
        let level = ui.ctx().animate_value_with_time(
            ui.id().with("station-level"),
            target,
            ui.style().animation_time * 2.0,
        );

        let knob_c = Pos2::new(stage.left() + stage.width() * 0.25, stage.center().y);
        let knob_r = (stage.width() * 0.185).min(stage.height() * 0.34);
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
        }
        let sel = ui
            .ctx()
            .animate_bool_responsive(knob.id, self.zone == Zone::Knob);
        let hover = ui
            .ctx()
            .animate_bool_responsive(knob.id.with("hover"), knob.hovered());

        let ring_on = lights.ring_enabled && level > 0.0;
        let led = |frac: f32| -> Color32 {
            if !ring_on {
                return UNLIT;
            }
            let c = ring_color(lights.ring_mode, lights.ring_color, frac, time);
            lit(c, level)
        };
        if ring_on {
            widgets::glow(
                &painter,
                knob_c,
                knob_r * 1.5,
                theme::alpha(led(0.0), 0.28 * level.max(0.3)),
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
        for i in 0..STATION_RING_LED_COUNT {
            let frac = i as f32 / STATION_RING_LED_COUNT as f32;
            let angle = frac * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            let p = knob_c + Vec2::angled(angle) * knob_r * 0.98;
            let color = led(frac);
            if ring_on {
                widgets::glow(&painter, p, dot * 2.6, theme::alpha(color, 0.5));
            }
            painter.circle_filled(p, dot, color);
            if ring_on {
                painter.circle_filled(p, dot * 0.5, mix(color, Color32::WHITE, 0.55 * level));
            }
        }
        painter.circle_stroke(
            knob_c,
            knob_r * 1.22,
            Stroke::new(2.0_f32, theme::alpha(theme::TEXT, sel)),
        );
        let (value, caption) = match (self.state.playback_volume, self.state.playback_muted) {
            (_, Some(true)) => ("Muted".to_owned(), "Volume"),
            (Some(_), _) => (format!("{:.0}%", self.volume.value), "Volume"),
            _ => ("Volume".to_owned(), "knob"),
        };
        painter.text(
            knob_c - Vec2::new(0.0, 8.0),
            Align2::CENTER_CENTER,
            value,
            theme::strong((knob_r * 0.28).clamp(16.0, 26.0)),
            theme::TEXT,
        );
        painter.text(
            knob_c + Vec2::new(0.0, 15.0),
            Align2::CENTER_CENTER,
            caption,
            theme::body(12.0),
            theme::TEXT_MUTED,
        );

        let gap = 12.0;
        let left = stage.left() + stage.width() * 0.5;
        let w = ((stage.right() - 22.0 - left) - gap * 2.0) / 3.0;
        let h = w.min((stage.height() - 60.0 - gap) / 2.0).min(120.0);
        let top = stage.center().y - h - gap * 0.5;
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
            }
            let sel = ui.ctx().animate_bool_responsive(resp.id, selected);
            let hover = ui
                .ctx()
                .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
            let on = lights.is_button_on(i) && level > 0.0;
            let color = if on {
                lit(lights.button_colors[i], level)
            } else {
                UNLIT
            };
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
            painter.text(
                r.center() - Vec2::new(0.0, 10.0),
                Align2::CENTER_CENTER,
                *glyph,
                theme::icons(20.0),
                if on { color } else { theme::TEXT_MUTED },
            );
            painter.text(
                r.center() + Vec2::new(0.0, 17.0),
                Align2::CENTER_CENTER,
                *name,
                theme::body(12.0),
                mix(theme::TEXT_SOFT, theme::TEXT, sel),
            );
            widgets::focus_ring(ui, &resp, r, 14);
        }
        widgets::focus_ring(ui, &knob, knob.rect.shrink(knob_r * 0.04), 255);
    }

    fn draw_inspector(&mut self, ui: &mut Ui) {
        if !self.state.config.lighting.all_lights_enabled {
            widgets::heading(ui, "Lights are off");
            widgets::note(ui, "Turn them on to change colors and effects.");
            ui.add_space(6.0);
            if widgets::button(ui, Some(icon::LIGHT), "Turn lights on", Kind::Primary).clicked() {
                self.state.config.lighting.all_lights_enabled = true;
            }
            ui.add_space(18.0);
            let lights = &mut self.state.config.lighting;
            if option_row(ui, "Show volume changes", lights.volume_display) {
                lights.volume_display = !lights.volume_display;
            }
            widgets::note(
                ui,
                "The volume ring lights up for 2 seconds when you change the volume.",
            );
            return;
        }
        match self.zone {
            Zone::Knob => self.draw_knob_inspector(ui),
            Zone::Button(i) => self.draw_button_inspector(ui, i.min(STATION_BUTTON_COUNT - 1)),
        }
    }

    fn draw_knob_inspector(&mut self, ui: &mut Ui) {
        let time = self.clock();
        let lights = &mut self.state.config.lighting;
        if title_row(ui, "Volume knob", lights.ring_enabled) {
            lights.ring_enabled = !lights.ring_enabled;
        }
        ui.add_space(10.0);
        ui.add_enabled_ui(lights.ring_enabled, |ui| {
            widgets::section(ui, "Effect");
            let size = Vec2::new((ui.available_width() - 10.0) / 2.0, 58.0);
            egui::Grid::new("effects")
                .spacing(Vec2::splat(10.0))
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
        ui.add_space(10.0);
        ui.add_enabled_ui(on, |ui| {
            widgets::section(ui, "Color");
            widgets::color_choice(ui, &mut lights.button_colors[i]);
        });

        ui.add_space(14.0);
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
        lights.all_lights_enabled && lights.ring_enabled
    }
}

fn title_row(ui: &mut Ui, title: &str, on: bool) -> bool {
    ui.allocate_ui(Vec2::new(ui.available_width(), 34.0), |ui| {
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
    let c = Pos2::new(rect.left() + 28.0, rect.center().y);
    for i in 0..12 {
        let frac = i as f32 / 12.0;
        let rgb = ring_color(mode, color, frac, time);
        ui.painter().circle_filled(
            c + Vec2::angled(frac * std::f32::consts::TAU) * 12.0,
            2.1,
            Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
        );
    }
    ui.painter().text(
        Pos2::new(rect.left() + 52.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::strong(13.0),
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

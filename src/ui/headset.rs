//! Headset page: live battery / volume / mix, notification sounds and app settings.

use super::theme::{self, icon};
use super::widgets::{self, Kind};
use super::{StudioApp, WorkerCommand};
use crate::protocol::PromptSoundMode;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Key, Layout, Pos2, Rect, Sense, Ui, Vec2,
};

impl StudioApp {
    pub(super) fn draw_headset(&mut self, ui: &mut Ui, rect: Rect) {
        let w = (rect.width() - 16.0) * 0.5;
        let left = Rect::from_min_size(rect.min, Vec2::new(w, rect.height()));
        let right = left.translate(Vec2::new(w + 16.0, 0.0));
        let sounds = Rect::from_min_size(right.min, Vec2::new(w, 210.0));
        let app = Rect::from_min_max(Pos2::new(right.left(), sounds.bottom() + 16.0), right.max);
        widgets::card(ui, left, |ui| self.draw_live_status(ui));
        widgets::card(ui, sounds, |ui| self.draw_sounds(ui));
        widgets::card(ui, app, |ui| self.draw_app_settings(ui));
    }

    fn draw_live_status(&mut self, ui: &mut Ui) {
        widgets::heading(ui, "Right now");
        ui.add_space(6.0);
        let full = ui.available_rect_before_wrap();
        let r = (full.width() * 0.17).min(70.0);
        let y = full.top() + r + 6.0;

        let battery = self.state.battery;
        let (color, caption) = match battery {
            Some(b) if b.charging => (theme::GREEN, "Charging"),
            Some(b) if b.percent <= 15 => (theme::ACCENT, "Battery low"),
            Some(_) => (theme::GREEN, "Battery"),
            None => (theme::RAISED, "Battery"),
        };
        let text = battery.map(|b| format!("{}%", b.percent));
        draw_gauge(
            ui,
            Pos2::new(full.left() + full.width() * 0.25, y),
            r,
            self.battery.value / 100.0,
            color,
            text.as_deref(),
            caption,
        );

        let muted = self.state.playback_muted == Some(true);
        let text = self
            .state
            .playback_volume
            .map(|v| format!("{}%", v.min(100)));
        draw_gauge(
            ui,
            Pos2::new(full.left() + full.width() * 0.75, y),
            r,
            self.volume.value / 100.0,
            if muted {
                theme::TEXT_MUTED
            } else {
                theme::ACCENT
            },
            text.as_deref(),
            if muted { "Muted" } else { "Volume" },
        );
        ui.add_space(r * 2.0 + 36.0);

        widgets::section(ui, "Game and chat balance");
        let (track, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
        let game = Pos2::new(track.left(), track.center().y);
        let chat = Pos2::new(track.right(), track.center().y);
        let p = ui.painter();
        p.text(
            game,
            Align2::LEFT_CENTER,
            "Game",
            theme::body(12.5),
            theme::TEXT_SOFT,
        );
        p.text(
            chat,
            Align2::RIGHT_CENTER,
            "Chat",
            theme::body(12.5),
            theme::TEXT_SOFT,
        );
        let bar = Rect::from_min_max(
            Pos2::new(track.left() + 46.0, track.center().y - 3.0),
            Pos2::new(track.right() - 42.0, track.center().y + 3.0),
        );
        p.rect_filled(bar, CornerRadius::same(3), theme::RAISED);
        p.circle_filled(bar.center(), 2.0, theme::TEXT_MUTED);
        if self.state.chat_mix_level.is_some() {
            let x = egui::lerp(bar.x_range(), self.mix.value);
            p.circle_filled(Pos2::new(x, bar.center().y), 8.0, Color32::WHITE);
        }
        widgets::note(ui, "Balance is set on the base station, volume there or with Gain on the Equalizer page.");

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            info_row(ui, "App version", env!("CARGO_PKG_VERSION"));
            info_row(
                ui,
                "Headset firmware",
                &self
                    .state
                    .headset_fw
                    .map_or("-".to_owned(), |v| format!("0x{v:04X}")),
            );
            info_row(
                ui,
                "Station firmware",
                &self.state.mcu_fw.map_or("-".to_owned(), |v| v.to_string()),
            );
            info_row(
                ui,
                "Serial number",
                self.state.serial.as_deref().unwrap_or("-"),
            );
            info_row(
                ui,
                "Onboard EQ slot",
                &self.state.config.onboard_slot.to_string(),
            );
        });
    }

    fn draw_sounds(&mut self, ui: &mut Ui) {
        widgets::heading(ui, "Headset notifications");
        widgets::note(ui, "What you hear for power, mute and low battery.");
        ui.add_space(4.0);
        let size = Vec2::new(ui.available_width(), 52.0);
        let mode = &mut self.state.config.prompt_mode;
        for (value, glyph, title, detail) in [
            (PromptSoundMode::Tone, icon::BELL, "Tones", "Short beeps"),
            (
                PromptSoundMode::Voice,
                icon::VOICE,
                "Voice",
                "Spoken messages",
            ),
        ] {
            if widgets::option_tile(ui, size, glyph, title, detail, *mode == value) {
                *mode = value;
            }
        }
    }

    fn draw_app_settings(&mut self, ui: &mut Ui) {
        widgets::heading(ui, "App");
        ui.add_space(2.0);
        ui.allocate_ui(Vec2::new(ui.available_width(), 42.0), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let on = self.state.startup_enabled;
                if widgets::toggle(ui, on, "Start with Windows") {
                    self.state.startup_enabled = !on;
                    self.send(WorkerCommand::SetStartup(!on));
                }
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        egui::RichText::new("Start with Windows")
                            .font(theme::strong(13.5))
                            .color(theme::TEXT),
                    );
                    widgets::note(ui, "Runs quietly in the tray.");
                });
            });
        });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new("Import a preset from NGENUITY")
                .font(theme::strong(13.5))
                .color(theme::TEXT),
        );
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.import_name)
                    .font(theme::body(13.5))
                    .hint_text("Preset name in NGENUITY")
                    .margin(egui::Margin::symmetric(12, 8))
                    .desired_width(ui.available_width() - 120.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let name = self.import_name.trim().to_owned();
            ui.add_enabled_ui(!name.is_empty(), |ui| {
                let clicked =
                    widgets::button(ui, Some(icon::IMPORT), "Import", Kind::Quiet).clicked();
                if (clicked || enter) && !name.is_empty() {
                    self.import_from_ngenuity(name);
                }
            });
        });
        ui.add_space(8.0);
        ui.allocate_ui(Vec2::new(ui.available_width(), 42.0), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.restart_station_button(ui);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        egui::RichText::new("Base station not responding?")
                            .font(theme::strong(13.5))
                            .color(theme::TEXT),
                    );
                    widgets::note(ui, "Restart it instead of replugging.");
                });
            });
        });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            widgets::note(ui, "Closing this window keeps your settings active.");
        });
    }
}

fn info_row(ui: &mut Ui, label: &str, value: &str) {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 18.0), Sense::hover());
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, format!("{label}: {value}"))
    });
    let p = ui.painter();
    p.text(
        r.left_center(),
        Align2::LEFT_CENTER,
        label,
        theme::body(12.5),
        theme::TEXT_MUTED,
    );
    p.text(
        r.right_center(),
        Align2::RIGHT_CENTER,
        value,
        theme::body(12.5),
        theme::TEXT_SOFT,
    );
}

fn draw_gauge(
    ui: &Ui,
    center: Pos2,
    radius: f32,
    t: f32,
    color: Color32,
    value: Option<&str>,
    caption: &str,
) {
    let p = ui.painter();
    widgets::gauge(
        p,
        center,
        radius,
        if value.is_some() { t } else { 0.0 },
        color,
    );
    p.text(
        center,
        Align2::CENTER_CENTER,
        value.unwrap_or("-"),
        theme::strong(24.0),
        theme::TEXT,
    );
    p.text(
        center + Vec2::new(0.0, radius * 0.86),
        Align2::CENTER_CENTER,
        caption,
        theme::body(12.5),
        theme::TEXT_MUTED,
    );
}

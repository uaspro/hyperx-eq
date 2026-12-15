//! Settings page: app options, the PC keyboard shortcuts and device details.

use super::theme::{self, icon, mix};
use super::widgets::{self, Kind};
use super::headset::info_row;
use super::{StudioApp, WorkerCommand};
use crate::buttons::ActionHostDependency;
use crate::config::{Config, ngenuity_preset_names};
use crate::shortcuts::{
    ALL_SHORTCUT_ACTIONS, ShortcutAction, ShortcutCombo, ShortcutKey, ShortcutModifiers,
    ShortcutRegistrationState,
};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Key, Layout, Pos2, Rect, Sense, Ui, Vec2, WidgetInfo,
    WidgetType,
};
use std::path::Path;

/// What's new in each version, and where updates are downloaded. The app itself never goes online.
pub(super) const RELEASES_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");

/// The presets NGENUITY's `preferences.json` offers to import (read only).
pub(super) enum NgenuityPresets {
    NotInstalled,
    Unreadable(String),
    Found(Vec<String>),
}

impl NgenuityPresets {
    fn read(path: &Path) -> Self {
        if !path.is_file() {
            return Self::NotInstalled;
        }
        match ngenuity_preset_names(path) {
            Ok(names) => Self::Found(names),
            Err(e) => Self::Unreadable(e),
        }
    }
}

impl StudioApp {
    pub(super) fn draw_settings(&mut self, ui: &mut Ui, rect: Rect) {
        let w = (rect.width() - 16.0) * 0.5;
        let left = Rect::from_min_size(rect.min, Vec2::new(w, rect.height()));
        let right = left.translate(Vec2::new(w + 16.0, 0.0));
        widgets::card(ui, left, |ui| self.draw_app_settings(ui));
        widgets::card(ui, right, |ui| {
            widgets::heading(ui, "PC shortcuts");
            ui.add_space(6.0);
            self.draw_shortcuts_tab(ui);
        });
    }

    fn draw_app_settings(&mut self, ui: &mut Ui) {
        widgets::heading(ui, "App");
        ui.add_space(6.0);
        ui.spacing_mut().item_spacing.y = 8.0;
        let on = self.state.startup_enabled;
        widgets::well(ui, |ui| {
            if widgets::icon_switch_row(
                ui,
                icon::POWER,
                theme::TEXT_SOFT,
                "Start with Windows",
                "Runs quietly in the tray",
                on,
                |_| {},
            ) {
                self.state.startup_enabled = !on;
                self.send(WorkerCommand::SetStartup(!on));
            }
        });
        let notify = self.state.config.low_battery_notification;
        widgets::well(ui, |ui| {
            if widgets::icon_switch_row(
                ui,
                icon::BATTERY_LOW,
                theme::TEXT_SOFT,
                "Low battery notification",
                "A Windows notification once the headset drops below 15%",
                notify,
                |_| {},
            ) {
                self.state.config.low_battery_notification = !notify;
            }
        });
        widgets::well(ui, |ui| self.draw_ngenuity_import(ui));
        widgets::section(ui, "Troubleshooting");
        widgets::well(ui, |ui| {
            ui.allocate_ui(Vec2::new(ui.available_width(), 36.0), |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.restart_station_button(ui);
                    let (r, resp) =
                        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
                    widgets::icon_badge(
                        ui.painter(),
                        Pos2::new(r.left() + 14.0, r.center().y),
                        icon::WARNING,
                        theme::TEXT_SOFT,
                    );
                    ui.painter().text(
                        Pos2::new(r.left() + 38.0, r.center().y),
                        egui::Align2::LEFT_CENTER,
                        "Station stuck?",
                        theme::strong(13.0),
                        theme::TEXT,
                    );
                    resp.on_hover_text("Restarting it is the same as unplugging and replugging it");
                });
            });
        });
        self.draw_troubleshooting_actions(ui);

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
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
            info_row(ui, "Serial number", self.state.serial.as_deref().unwrap_or("-"));
            ui.add_space(4.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 34.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    widgets::section(ui, "About");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, None, "Release notes", Kind::Quiet)
                            .on_hover_text(format!("Opens {RELEASES_URL} in your browser"))
                            .clicked()
                        {
                            self.send(WorkerCommand::OpenUrl(RELEASES_URL.to_owned()));
                        }
                    });
                },
            );
        });
    }

    /// Copy one of the presets saved in NGENUITY into the active slot, picked from a list.
    fn draw_ngenuity_import(&mut self, ui: &mut Ui) {
        let presets = self
            .ngenuity
            .take()
            .unwrap_or_else(|| NgenuityPresets::read(&self.ngenuity_path));
        ui.horizontal(|ui| {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(30.0, 34.0), Sense::hover());
            widgets::icon_badge(ui.painter(), r.center(), icon::IMPORT, theme::TEXT_SOFT);
            resp.on_hover_text("Copy a 10-band preset from HyperX NGENUITY into the active slot");
            let (text, detail) = match &presets {
                NgenuityPresets::Found(names) if !names.is_empty() => {
                    self.draw_ngenuity_picker(ui, names);
                    return;
                }
                NgenuityPresets::Found(_) => ("No NGENUITY presets found", None),
                NgenuityPresets::NotInstalled => ("NGENUITY is not installed", None),
                NgenuityPresets::Unreadable(e) => ("Could not read NGENUITY presets", Some(e)),
            };
            let label = ui.label(
                egui::RichText::new(text)
                    .font(theme::body(13.0))
                    .color(theme::TEXT_MUTED),
            );
            if let Some(detail) = detail {
                label.on_hover_text(detail);
            }
        });
        self.ngenuity = Some(presets);
    }

    fn draw_ngenuity_picker(&mut self, ui: &mut Ui, names: &[String]) {
        let mut pick = self.ngenuity_pick.take().filter(|p| names.contains(p));
        let (shown, color) = match &pick {
            Some(name) => (name.as_str(), theme::TEXT),
            None => ("Pick an NGENUITY preset", theme::TEXT_MUTED),
        };
        let shown = egui::RichText::new(shown).color(color);
        // Room for the Import button next to the list.
        let w = (ui.available_width() - 80.0).max(80.0);
        ui.allocate_ui_with_layout(
            Vec2::new(w, 34.0),
            Layout::left_to_right(Align::Min),
            |ui| {
                // As tall as the Import button next to it, so the row keeps its height.
                ui.spacing_mut().interact_size.y = 34.0;
                ui.spacing_mut().button_padding.y = 7.0;
                let combo = egui::ComboBox::from_id_salt("ngenuity-preset")
                    .selected_text(shown)
                    .width(w)
                    .height(220.0)
                    .wrap_mode(egui::TextWrapMode::Truncate)
                    .show_ui(ui, |ui| {
                        for name in names {
                            // egui closes the list on mouse clicks only; keys and screen
                            // readers pick too.
                            if ui.selectable_value(&mut pick, Some(name.clone()), name).clicked() {
                                ui.memory_mut(|m| m.close_popup());
                            }
                        }
                    });
                combo.response.widget_info(|| {
                    WidgetInfo::labeled(WidgetType::ComboBox, ui.is_enabled(), "NGENUITY preset")
                });
            },
        );
        ui.add_enabled_ui(pick.is_some(), |ui| {
            if widgets::named_button(ui, None, "Import", "Import from NGENUITY", Kind::Quiet)
                .on_hover_text("Copy this preset into the active slot")
                .clicked()
                && let Some(name) = pick.clone()
            {
                self.import_from_ngenuity(name);
            }
        });
        self.ngenuity_pick = pick;
    }

    /// The tray menu's former developer items: force-write the EQ, open the settings folder and
    /// the log file.
    fn draw_troubleshooting_actions(&mut self, ui: &mut Ui) {
        widgets::well(ui, |ui| {
            ui.horizontal(|ui| {
                let chip = |ui: &mut Ui, label: &str, enabled: bool, tip: &str| {
                    let resp = ui.scope(|ui| widgets::chip(ui, label, label, enabled, false));
                    resp.response.on_hover_text(tip);
                    resp.inner
                };
                let live = self.connected();
                let tip = if live {
                    "Writes the active slot to the headset again, even if it already matches"
                } else {
                    "Available when the headset is connected"
                };
                if chip(ui, "Re-apply EQ now", live, tip) {
                    self.reapply_eq();
                }
                if chip(ui, "Open settings folder", true, "config.toml and the headset backups") {
                    let folder = Config::config_dir();
                    self.send(WorkerCommand::OpenUrl(folder.to_string_lossy().into_owned()));
                }
                if chip(ui, "Open log file", true, "What the background service did, for bug reports") {
                    let log = crate::log::log_path();
                    self.send(WorkerCommand::OpenUrl(log.to_string_lossy().into_owned()));
                }
            });
        });
    }

    pub(super) fn draw_shortcuts_tab(&mut self, ui: &mut Ui) {
        self.poll_shortcut_capture(ui);
        ui.spacing_mut().item_spacing.y = 6.0;

        let master_on = self.state.config.shortcuts.enabled;
        let counts = self
            .state
            .shortcuts
            .as_ref()
            .map(|s| (s.active_count(), s.issue_count()));
        if widgets::switch_row(
            ui,
            "Enable global shortcuts",
            Some(ActionHostDependency::RequiresAppTray.badge()),
            master_on,
            |ui| {
                if let Some((active, issues)) = counts.filter(|_| master_on) {
                    if issues > 0 {
                        let s = if issues == 1 { "" } else { "s" };
                        widgets::pill(ui, &format!("{issues} issue{s}"), widgets::Tone::Warn);
                    } else {
                        widgets::pill(ui, &format!("{active} on"), widgets::Tone::Good);
                    }
                }
            },
        ) {
            self.state.config.shortcuts.enabled = !master_on;
        }

        let (message, color) = if let Some(target) = self.capturing_shortcut {
            (
                format!(
                    "Press the keys for “{}”. Esc cancels, Backspace clears.",
                    shortcut_row_label(target)
                ),
                theme::ACCENT,
            )
        } else if self.state.shortcuts.is_none() && !self.service_down {
            (
                "Restart the background service to activate global shortcuts.".to_owned(),
                theme::AMBER,
            )
        } else if !self.connected() {
            (
                "Shortcuts act only while the headset is connected.".to_owned(),
                theme::TEXT_MUTED,
            )
        } else if let Some(feedback) = self
            .state
            .shortcuts
            .as_ref()
            .and_then(|s| s.last_feedback.as_deref())
        {
            (format!("Last used: {feedback}"), theme::TEXT_MUTED)
        } else {
            (
                "Click a shortcut, then press the keys you want, such as Ctrl+Alt+M.".to_owned(),
                theme::TEXT_MUTED,
            )
        };
        ui.label(egui::RichText::new(message).font(theme::body(11.5)).color(color));

        let footer_h = 40.0;
        let list_h = (ui.available_height() - footer_h).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("global-shortcuts-list")
            .max_height(list_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let mut current_cat = "";
                for action in ALL_SHORTCUT_ACTIONS {
                    if action.category() != current_cat {
                        if !current_cat.is_empty() {
                            ui.add_space(8.0);
                        }
                        current_cat = action.category();
                        widgets::section(ui, current_cat);
                    }
                    self.draw_shortcut_row(ui, action);
                }
            });

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            let has_any = !self.state.config.shortcuts.bindings.is_empty();
            ui.add_enabled_ui(has_any, |ui| {
                if widgets::button(ui, Some(icon::DELETE), "Clear all shortcuts", Kind::Quiet)
                    .clicked()
                {
                    self.capturing_shortcut = None;
                    self.state.config.shortcuts.clear_all();
                    self.toast("All global shortcuts cleared");
                }
            });
        });
    }

    fn draw_shortcut_row(&mut self, ui: &mut Ui, action: ShortcutAction) {
        let capturing = self.capturing_shortcut == Some(action);
        let binding = self.state.config.shortcuts.binding_for(action).copied();
        let local_dup = self.state.config.shortcuts.duplicate_conflict_for(action);
        let runtime_state = self
            .state
            .shortcuts
            .as_ref()
            .map(|s| s.status_for(action));

        let issue = if let Some(other) = local_dup {
            Some((
                theme::AMBER,
                format!(
                    "Same keys as “{}”. Change one of them; neither works until then.",
                    shortcut_row_label(other)
                ),
            ))
        } else {
            match runtime_state {
                Some(ShortcutRegistrationState::DuplicateConflict { other_action }) => Some((
                    theme::AMBER,
                    format!(
                        "Same keys as “{}”. Change one of them; neither works until then.",
                        shortcut_row_label(other_action)
                    ),
                )),
                Some(ShortcutRegistrationState::OsCollision { win32_error }) => Some((
                    theme::ACCENT,
                    format!(
                        "Windows or another app already uses these keys (error {win32_error}). Pick different keys."
                    ),
                )),
                Some(ShortcutRegistrationState::InvalidBinding { reason }) => {
                    Some((theme::ACCENT, reason))
                }
                _ => None,
            }
        };
        let paused = binding.is_some_and(|b| !b.enabled);

        ui.allocate_ui(Vec2::new(ui.available_width(), 30.0), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if binding.is_some() {
                    let clear_label = format!("Clear {}", action.label());
                    if widgets::small_icon_button(ui, icon::CLOSE, &clear_label, true, false) {
                        self.state.config.shortcuts.clear_binding(action);
                        if capturing {
                            self.capturing_shortcut = None;
                        }
                    }
                }
                let display = if capturing {
                    "Press keys…".to_owned()
                } else if let Some(b) = binding {
                    b.combo.display()
                } else {
                    "Add".to_owned()
                };
                let bind_label = format!("Bind {}", action.label());
                if shortcut_bind_button(ui, &display, &bind_label, capturing, binding.is_some()) {
                    self.capturing_shortcut = if capturing { None } else { Some(action) };
                }
                if let Some((color, tip)) = &issue {
                    ui.label(
                        egui::RichText::new(icon::WARNING)
                            .font(theme::icons(13.0))
                            .color(*color),
                    )
                    .on_hover_text(tip);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let w = ui.available_width();
                    let color = if paused { theme::TEXT_MUTED } else { theme::TEXT_SOFT };
                    let galley =
                        widgets::elided(ui, shortcut_row_label(action), theme::body(12.5), color, w);
                    let resp = ui.label(galley);
                    if paused {
                        resp.on_hover_text("Paused in your settings. Set the keys again to turn it back on.");
                    }
                });
            });
        });
    }

    fn poll_shortcut_capture(&mut self, ui: &mut Ui) {
        let Some(action) = self.capturing_shortcut else {
            return;
        };
        let events: Vec<egui::Event> = ui.ctx().input(|i| i.events.clone());
        for ev in events {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = ev
            else {
                continue;
            };
            if key == Key::Escape {
                self.capturing_shortcut = None;
                return;
            }
            if key == Key::Backspace && !modifiers.ctrl && !modifiers.alt && !modifiers.command {
                self.state.config.shortcuts.clear_binding(action);
                self.capturing_shortcut = None;
                return;
            }
            let Some(mapped) = map_egui_key(key) else {
                continue;
            };
            let combo = ShortcutCombo::new(
                ShortcutModifiers::new(
                    modifiers.ctrl || modifiers.command,
                    modifiers.alt,
                    modifiers.shift,
                    false,
                ),
                mapped,
            );
            if let Err(reason) = combo.validate() {
                self.push_toast(reason.to_owned(), true, false);
                return;
            }
            self.state.config.shortcuts.set_binding(action, combo, true);
            self.capturing_shortcut = None;
            if let Some(other) = self.state.config.shortcuts.duplicate_conflict_for(action) {
                self.push_toast(
                    format!(
                        "{} conflicts with `{}`; change one before it can activate.",
                        combo.display(),
                        other.label()
                    ),
                    true,
                    false,
                );
            }
            return;
        }
    }

}

/// Shorter names for the shortcut list, where the section heading already gives context.
fn shortcut_row_label(action: ShortcutAction) -> &'static str {
    match action {
        ShortcutAction::ChatMixTowardGame => "Mix toward Game",
        ShortcutAction::ChatMixTowardChat => "Mix toward Chat",
        ShortcutAction::ChatMixCenter => "Center the mix",
        other => other.label(),
    }
}

fn shortcut_bind_button(
    ui: &mut Ui,
    display: &str,
    accessible: &str,
    capturing: bool,
    bound: bool,
) -> bool {
    let fg = if capturing {
        Color32::WHITE
    } else if bound {
        theme::TEXT
    } else {
        theme::TEXT_SOFT
    };
    let text = ui
        .painter()
        .layout_no_wrap(display.to_owned(), theme::strong(12.0), fg);
    let size = Vec2::new((text.size().x + 20.0).max(92.0), 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), accessible));
    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    let fill = if capturing {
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
}


fn map_egui_key(key: Key) -> Option<ShortcutKey> {
    Some(match key {
        Key::A => ShortcutKey::A,
        Key::B => ShortcutKey::B,
        Key::C => ShortcutKey::C,
        Key::D => ShortcutKey::D,
        Key::E => ShortcutKey::E,
        Key::F => ShortcutKey::F,
        Key::G => ShortcutKey::G,
        Key::H => ShortcutKey::H,
        Key::I => ShortcutKey::I,
        Key::J => ShortcutKey::J,
        Key::K => ShortcutKey::K,
        Key::L => ShortcutKey::L,
        Key::M => ShortcutKey::M,
        Key::N => ShortcutKey::N,
        Key::O => ShortcutKey::O,
        Key::P => ShortcutKey::P,
        Key::Q => ShortcutKey::Q,
        Key::R => ShortcutKey::R,
        Key::S => ShortcutKey::S,
        Key::T => ShortcutKey::T,
        Key::U => ShortcutKey::U,
        Key::V => ShortcutKey::V,
        Key::W => ShortcutKey::W,
        Key::X => ShortcutKey::X,
        Key::Y => ShortcutKey::Y,
        Key::Z => ShortcutKey::Z,
        Key::Num0 => ShortcutKey::Num0,
        Key::Num1 => ShortcutKey::Num1,
        Key::Num2 => ShortcutKey::Num2,
        Key::Num3 => ShortcutKey::Num3,
        Key::Num4 => ShortcutKey::Num4,
        Key::Num5 => ShortcutKey::Num5,
        Key::Num6 => ShortcutKey::Num6,
        Key::Num7 => ShortcutKey::Num7,
        Key::Num8 => ShortcutKey::Num8,
        Key::Num9 => ShortcutKey::Num9,
        Key::F1 => ShortcutKey::F1,
        Key::F2 => ShortcutKey::F2,
        Key::F3 => ShortcutKey::F3,
        Key::F4 => ShortcutKey::F4,
        Key::F5 => ShortcutKey::F5,
        Key::F6 => ShortcutKey::F6,
        Key::F7 => ShortcutKey::F7,
        Key::F8 => ShortcutKey::F8,
        Key::F9 => ShortcutKey::F9,
        Key::F10 => ShortcutKey::F10,
        Key::F11 => ShortcutKey::F11,
        Key::F12 => ShortcutKey::F12,
        Key::F13 => ShortcutKey::F13,
        Key::F14 => ShortcutKey::F14,
        Key::F15 => ShortcutKey::F15,
        Key::F16 => ShortcutKey::F16,
        Key::F17 => ShortcutKey::F17,
        Key::F18 => ShortcutKey::F18,
        Key::F19 => ShortcutKey::F19,
        Key::F20 => ShortcutKey::F20,
        Key::F21 => ShortcutKey::F21,
        Key::F22 => ShortcutKey::F22,
        Key::F23 => ShortcutKey::F23,
        Key::F24 => ShortcutKey::F24,
        Key::ArrowUp => ShortcutKey::ArrowUp,
        Key::ArrowDown => ShortcutKey::ArrowDown,
        Key::ArrowLeft => ShortcutKey::ArrowLeft,
        Key::ArrowRight => ShortcutKey::ArrowRight,
        Key::Home => ShortcutKey::Home,
        Key::End => ShortcutKey::End,
        Key::PageUp => ShortcutKey::PageUp,
        Key::PageDown => ShortcutKey::PageDown,
        Key::Insert => ShortcutKey::Insert,
        Key::Delete => ShortcutKey::Delete,
        Key::Minus => ShortcutKey::Minus,
        Key::Equals => ShortcutKey::Equals,
        Key::OpenBracket => ShortcutKey::OpenBracket,
        Key::CloseBracket => ShortcutKey::CloseBracket,
        _ => return None,
    })
}

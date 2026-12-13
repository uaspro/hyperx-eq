//! Headset page: live battery / volume / playback mute / Game-Chat mixer,
//! notification sounds and app settings.

use super::theme::{self, icon, mix};
use super::widgets::{self, Kind};
use super::{StudioApp, WorkerCommand};
use crate::protocol::{
    CHAT_MIX_CENTER, CHAT_MIX_STEP_MAX, CHAT_MIX_STEP_MIN, PromptSoundMode, chat_mix_raw_to_step,
    chat_mix_step_to_raw, format_chat_mix_step,
};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Pos2, Rect, Sense,
    Stroke, StrokeKind, Ui, Vec2, WidgetInfo, WidgetType,
};

const MIX_WHEEL_STEP: f32 = 30.0;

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
        let live = self.connected();
        let has_synced = self.has_synced();
        let freshness = self.freshness_label();

        ui.horizontal(|ui| {
            widgets::heading(
                ui,
                if live || !has_synced {
                    "Right now"
                } else {
                    "Last synced"
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (dot, fg, bg) = if live {
                    (theme::GREEN, theme::GREEN, Color32::from_rgb(20, 40, 32))
                } else if has_synced {
                    (theme::AMBER, theme::AMBER, Color32::from_rgb(46, 36, 22))
                } else {
                    (theme::TEXT_MUTED, theme::TEXT_MUTED, theme::RAISED)
                };
                status_pill(ui, Some(dot), &freshness, fg, bg);
            });
        });

        ui.add_space(4.0);
        let full = ui.available_rect_before_wrap();
        let r = (full.width() * 0.115).clamp(38.0, 48.0);
        let y = full.top() + r + 4.0;

        let show_values = live || has_synced;
        let battery = self.state.battery.filter(|_| show_values);
        let (color, caption) = match battery {
            Some(_) if !live => (theme::TEXT_MUTED, "Battery (cached)"),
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
            live,
        );

        let muted = self.state.playback_muted.filter(|_| show_values) == Some(true);
        let vol_text = self
            .state
            .playback_volume
            .filter(|_| show_values)
            .map(|v| format!("{}%", v.min(100)));
        let vol_caption = match (live, muted) {
            (false, true) if vol_text.is_some() => "Muted (cached)",
            (false, false) if vol_text.is_some() => "Volume (cached)",
            (_, true) => "Muted",
            (_, false) => "Volume",
        };
        draw_gauge(
            ui,
            Pos2::new(full.left() + full.width() * 0.75, y),
            r,
            self.volume.value / 100.0,
            if !live || muted {
                theme::TEXT_MUTED
            } else {
                theme::ACCENT
            },
            vol_text.as_deref(),
            vol_caption,
            live,
        );
        ui.add_space(r * 2.0 + 18.0);

        self.draw_playback_mute(ui, live, show_values);
        ui.add_space(8.0);
        self.draw_chat_mix(ui, live, show_values);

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
            info_row(
                ui,
                "Serial number",
                self.state.serial.as_deref().unwrap_or("-"),
            );
            let slot_idx = self
                .state
                .onboard_profiles
                .as_ref()
                .and_then(|p| p.confirmed_active_slot)
                .unwrap_or(self.state.config.onboard_slot);
            let slot_summary = format!(
                "Slot {slot_idx} · {} ({})",
                self.state.config.slot_name(slot_idx),
                if self.state.config.lock_active_profile {
                    "Locked"
                } else {
                    "Follow"
                }
            );
            info_row(ui, "Onboard EQ slot", &slot_summary);
        });
    }

    fn draw_playback_mute(&mut self, ui: &mut Ui, live: bool, show_values: bool) {
        let known_muted = self.state.playback_muted.filter(|_| show_values);
        let checked = known_muted.unwrap_or(false);
        let interactive = live && known_muted.is_some();
        let (state_text, state_fg, state_bg) = match known_muted {
            Some(true) => (
                "Muted",
                if live { theme::AMBER } else { theme::TEXT_MUTED },
                if live {
                    Color32::from_rgb(46, 36, 22)
                } else {
                    theme::RAISED
                },
            ),
            Some(false) => (
                "Audible",
                if live { theme::GREEN } else { theme::TEXT_MUTED },
                if live {
                    Color32::from_rgb(20, 40, 32)
                } else {
                    theme::RAISED
                },
            ),
            None => ("Unknown", theme::TEXT_MUTED, theme::RAISED),
        };

        Frame::new()
            .fill(theme::WELL)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 7))
            .show(ui, |ui| {
                ui.allocate_ui(Vec2::new(ui.available_width(), 26.0), |ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(interactive, |ui| {
                            if widgets::toggle(ui, checked, "Mute playback") {
                                self.set_playback_muted(!checked);
                            }
                        });
                        status_pill(ui, None, state_text, state_fg, state_bg);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(if checked {
                                    icon::MUTED
                                } else {
                                    icon::VOLUME
                                })
                                .font(theme::icons(15.0))
                                .color(if !live {
                                    theme::TEXT_MUTED
                                } else if checked {
                                    theme::AMBER
                                } else {
                                    theme::TEXT_SOFT
                                }),
                            );
                            ui.label(
                                egui::RichText::new("Mute playback")
                                    .font(theme::strong(13.0))
                                    .color(if live { theme::TEXT } else { theme::TEXT_SOFT }),
                            );
                        });
                    });
                });
            });
    }

    fn draw_chat_mix(&mut self, ui: &mut Ui, live: bool, show_values: bool) {
        let current_raw = self
            .state
            .chat_mix_level
            .filter(|_| show_values)
            .filter(|&v| chat_mix_raw_to_step(v).is_ok());
        let current_step = current_raw.and_then(|v| chat_mix_raw_to_step(v).ok());
        let interactive = live && current_step.is_some();
        let focus = self.state.config.chat_mix.sanitized();

        Frame::new()
            .fill(theme::WELL)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    widgets::section(ui, "Game and chat balance");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let toggle_label = if self.editing_mix_focus {
                            "Done"
                        } else {
                            "Customize"
                        };
                        if compact_button(
                            ui,
                            toggle_label,
                            if self.editing_mix_focus {
                                "Close focus step picker"
                            } else {
                                "Choose where Game focus and Chat focus jump"
                            },
                            self.editing_mix_focus,
                        ) {
                            self.editing_mix_focus = !self.editing_mix_focus;
                        }
                        let (label, fg, bg) = match current_step {
                            Some(step) => (
                                format_chat_mix_step(step),
                                if !live {
                                    theme::TEXT_MUTED
                                } else if step == 0 {
                                    theme::GREEN
                                } else {
                                    theme::TEXT
                                },
                                if !live {
                                    theme::RAISED
                                } else if step == 0 {
                                    Color32::from_rgb(20, 40, 32)
                                } else {
                                    Color32::from_rgb(54, 22, 32)
                                },
                            ),
                            None => ("Unknown".to_owned(), theme::TEXT_MUTED, theme::RAISED),
                        };
                        status_pill(ui, None, &label, fg, bg);
                    });
                });

                ui.add_space(2.0);
                let sense = if interactive {
                    Sense::click_and_drag()
                } else {
                    Sense::hover()
                };
                let (track, resp) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), sense);
                resp.widget_info(|| {
                    WidgetInfo::slider(
                        interactive,
                        current_step.unwrap_or(0) as f64,
                        "Game and chat balance",
                    )
                });

                let track_y = track.top() + 13.0;
                let bar = Rect::from_min_max(
                    Pos2::new(track.left() + 44.0, track_y - 3.0),
                    Pos2::new(track.right() - 40.0, track_y + 3.0),
                );
                let step_x = |step: i8| {
                    let t = (step - CHAT_MIX_STEP_MIN) as f32
                        / (CHAT_MIX_STEP_MAX - CHAT_MIX_STEP_MIN) as f32;
                    egui::lerp(bar.x_range(), t)
                };

                if let Some(old_step) = current_step
                    && interactive
                {
                    if resp.double_clicked() {
                        self.set_chat_mix_immediate(CHAT_MIX_CENTER);
                    } else {
                        let mut next_step = old_step;
                        if resp.is_pointer_button_down_on()
                            && let Some(ptr) = resp.interact_pointer_pos()
                        {
                            if ui.input(|i| i.pointer.primary_pressed()) {
                                resp.request_focus();
                                let offset = step_x(old_step) - ptr.x;
                                self.mix_grab_offset =
                                    if offset.abs() <= 14.0 { offset } else { 0.0 };
                            }
                            let x = ptr.x + self.mix_grab_offset;
                            let t = ((x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
                            next_step = (CHAT_MIX_STEP_MIN as f32
                                + (t * (CHAT_MIX_STEP_MAX - CHAT_MIX_STEP_MIN) as f32).round())
                                as i8;
                        }
                        if resp.hovered() {
                            let travel = ui.input(|i| i.raw_scroll_delta.x + i.raw_scroll_delta.y);
                            self.mix_wheel_travel += travel;
                            if travel != 0.0 && self.mix_wheel_travel.abs() >= MIX_WHEEL_STEP {
                                next_step = (next_step + self.mix_wheel_travel.signum() as i8)
                                    .clamp(CHAT_MIX_STEP_MIN, CHAT_MIX_STEP_MAX);
                                self.mix_wheel_travel = 0.0;
                            }
                        }
                        if resp.has_focus() {
                            ui.memory_mut(|m| {
                                m.set_focus_lock_filter(
                                    resp.id,
                                    egui::EventFilter {
                                        horizontal_arrows: true,
                                        vertical_arrows: true,
                                        ..Default::default()
                                    },
                                );
                            });
                            let delta = ui.input(|i| {
                                let right = i.num_presses(Key::ArrowRight) as i8
                                    + i.num_presses(Key::ArrowUp) as i8;
                                let left = i.num_presses(Key::ArrowLeft) as i8
                                    + i.num_presses(Key::ArrowDown) as i8;
                                right - left
                            });
                            if ui.input(|i| i.key_pressed(Key::Home)) {
                                next_step = CHAT_MIX_STEP_MIN;
                            } else if ui.input(|i| i.key_pressed(Key::End)) {
                                next_step = CHAT_MIX_STEP_MAX;
                            } else if delta != 0 {
                                next_step =
                                    (next_step + delta).clamp(CHAT_MIX_STEP_MIN, CHAT_MIX_STEP_MAX);
                            }
                        }
                        let next_step = next_step.clamp(CHAT_MIX_STEP_MIN, CHAT_MIX_STEP_MAX);
                        if next_step != old_step
                            && let Ok(raw) = chat_mix_step_to_raw(next_step)
                        {
                            self.state.chat_mix_level = Some(raw);
                            self.mix_dirty_since = Some(self.now);
                            self.last_mix_edit = self.now;
                        }
                    }
                }

                let live_step = self
                    .state
                    .chat_mix_level
                    .filter(|_| show_values)
                    .and_then(|v| chat_mix_raw_to_step(v).ok());
                let hot = ui.ctx().animate_bool_responsive(
                    resp.id,
                    interactive
                        && (resp.hovered() || resp.has_focus() || resp.is_pointer_button_down_on()),
                );
                let p = ui.painter();
                let game_color = if !live {
                    theme::TEXT_MUTED
                } else if live_step.is_some_and(|s| s < 0) {
                    theme::TEXT
                } else {
                    theme::TEXT_SOFT
                };
                let chat_color = if !live {
                    theme::TEXT_MUTED
                } else if live_step.is_some_and(|s| s > 0) {
                    theme::TEXT
                } else {
                    theme::TEXT_SOFT
                };
                p.text(
                    Pos2::new(track.left(), track_y),
                    Align2::LEFT_CENTER,
                    "Game",
                    theme::strong(12.0),
                    game_color,
                );
                p.text(
                    Pos2::new(track.right(), track_y),
                    Align2::RIGHT_CENTER,
                    "Chat",
                    theme::strong(12.0),
                    chat_color,
                );
                p.rect_filled(bar, CornerRadius::same(3), theme::RAISED);

                // Draw all 11 discrete steps (-5..=+5), highlighting center and custom focus positions.
                for step in CHAT_MIX_STEP_MIN..=CHAT_MIX_STEP_MAX {
                    let x = step_x(step);
                    let is_center = step == 0;
                    let is_focus = step == focus.game_focus || step == focus.chat_focus;
                    let half_h = if is_center {
                        6.5
                    } else if is_focus {
                        5.5
                    } else {
                        3.5
                    };
                    let tick_color = if is_center {
                        theme::TEXT_SOFT
                    } else if is_focus {
                        theme::alpha(theme::ACCENT, if live { 0.85 } else { 0.35 })
                    } else {
                        theme::HOVER
                    };
                    p.vline(
                        x,
                        (track_y - half_h)..=(track_y + half_h),
                        Stroke::new(
                            if is_center || is_focus {
                                1.6_f32
                            } else {
                                1.0_f32
                            },
                            tick_color,
                        ),
                    );
                }

                // Scale cues under the bar (-5, 0, +5) so the 11-step range is self-evident.
                let scale_y = track.bottom() - 4.0;
                for (step, text, align) in [
                    (CHAT_MIX_STEP_MIN, "-5", Align2::LEFT_BOTTOM),
                    (0, "0", Align2::CENTER_BOTTOM),
                    (CHAT_MIX_STEP_MAX, "+5", Align2::RIGHT_BOTTOM),
                ] {
                    p.text(
                        Pos2::new(step_x(step), scale_y),
                        align,
                        text,
                        theme::body(10.5),
                        theme::TEXT_MUTED,
                    );
                }

                if let Some(raw) = self
                    .state
                    .chat_mix_level
                    .filter(|_| show_values)
                    .filter(|&v| chat_mix_raw_to_step(v).is_ok())
                {
                    let shown_t = if resp.is_pointer_button_down_on() {
                        (raw - crate::protocol::CHAT_MIX_MIN) as f32 / 10.0
                    } else {
                        self.mix.value
                    };
                    let x = egui::lerp(bar.x_range(), shown_t);
                    let cx = bar.center().x;
                    let fill_color = if live {
                        theme::ACCENT
                    } else {
                        theme::TEXT_MUTED
                    };
                    if (x - cx).abs() > 1.0 {
                        let (lo, hi) = if x < cx { (x, cx) } else { (cx, x) };
                        p.rect_filled(
                            Rect::from_min_max(
                                Pos2::new(lo, bar.top()),
                                Pos2::new(hi, bar.bottom()),
                            ),
                            CornerRadius::same(3),
                            fill_color,
                        );
                    }
                    if live && hot > 0.0 {
                        p.circle_filled(
                            Pos2::new(x, track_y),
                            8.0 + hot * 5.0,
                            theme::alpha(theme::ACCENT, 0.22 * hot),
                        );
                    }
                    p.circle_filled(
                        Pos2::new(x, track_y),
                        7.5 + hot * 1.0,
                        if live { Color32::WHITE } else { theme::TEXT_MUTED },
                    );
                }
                widgets::focus_ring(ui, &resp, track.shrink2(Vec2::new(0.0, 1.0)), 8);
                let dragging_mix = resp.is_pointer_button_down_on();
                let resp = if interactive {
                    resp.on_hover_cursor(if dragging_mix {
                        egui::CursorIcon::ResizeHorizontal
                    } else {
                        egui::CursorIcon::PointingHand
                    })
                } else {
                    resp
                };
                if !dragging_mix {
                    resp.on_hover_text(if interactive {
                        "Drag, scroll, or use arrow keys. Double-click to reset to center."
                    } else {
                        "Available when the headset is connected"
                    });
                }

                ui.add_space(4.0);
                let gap = 8.0;
                let btn_w = ((ui.available_width() - gap * 2.0) / 3.0).max(70.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    ui.add_enabled_ui(interactive, |ui| {
                        let game_badge = format!("{}", focus.game_focus);
                        let game_tip = format!(
                            "Jump balance to {}",
                            format_chat_mix_step(focus.game_focus)
                        );
                        if mix_preset_button(
                            ui,
                            btn_w,
                            "Game focus",
                            &game_badge,
                            live && live_step == Some(focus.game_focus),
                            &game_tip,
                        ) {
                            self.set_chat_mix_immediate(focus.game_focus_raw());
                        }
                        if mix_preset_button(
                            ui,
                            btn_w,
                            "Center",
                            "0",
                            live && live_step == Some(0),
                            "Reset balance to Centered (0)",
                        ) {
                            self.set_chat_mix_immediate(CHAT_MIX_CENTER);
                        }
                        let chat_badge = format!("+{}", focus.chat_focus);
                        let chat_tip = format!(
                            "Jump balance to {}",
                            format_chat_mix_step(focus.chat_focus)
                        );
                        if mix_preset_button(
                            ui,
                            btn_w,
                            "Chat focus",
                            &chat_badge,
                            live && live_step == Some(focus.chat_focus),
                            &chat_tip,
                        ) {
                            self.set_chat_mix_immediate(focus.chat_focus_raw());
                        }
                    });
                });

                if self.editing_mix_focus {
                    ui.add_space(6.0);
                    self.draw_focus_picker(ui, focus);
                } else {
                    ui.add_space(3.0);
                    widgets::note(
                        ui,
                        if interactive {
                            "Drag, scroll, or double-click the slider to center."
                        } else {
                            "Connect the headset to adjust balance or playback mute."
                        },
                    );
                }
            });
    }

    fn draw_focus_picker(&mut self, ui: &mut Ui, focus: crate::config::ChatMixFocusConfig) {
        ui.spacing_mut().item_spacing.y = 4.0;
        let label_w = 72.0;
        let gap = 5.0;
        let pill_w = ((ui.available_width() - label_w - gap * 5.0) / 5.0).clamp(32.0, 48.0);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.add_sized(
                Vec2::new(label_w, 22.0),
                egui::Label::new(
                    egui::RichText::new("Game focus")
                        .font(theme::body(12.0))
                        .color(theme::TEXT_SOFT),
                ),
            );
            for step in CHAT_MIX_STEP_MIN..=-1 {
                let text = format!("{step}");
                let aria = format!("Set Game focus to {step}");
                if focus_step_pill(ui, pill_w, &text, &aria, focus.game_focus == step) {
                    self.state.config.chat_mix.game_focus = step;
                }
            }
        });

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.add_sized(
                Vec2::new(label_w, 22.0),
                egui::Label::new(
                    egui::RichText::new("Chat focus")
                        .font(theme::body(12.0))
                        .color(theme::TEXT_SOFT),
                ),
            );
            for step in 1..=CHAT_MIX_STEP_MAX {
                let text = format!("+{step}");
                let aria = format!("Set Chat focus to +{step}");
                if focus_step_pill(ui, pill_w, &text, &aria, focus.chat_focus == step) {
                    self.state.config.chat_mix.chat_focus = step;
                }
            }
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

fn status_pill(ui: &mut Ui, dot: Option<Color32>, text: &str, fg: Color32, bg: Color32) {
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if let Some(dot_color) = dot {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.0, dot_color);
                }
                ui.label(egui::RichText::new(text).font(theme::strong(11.5)).color(fg));
            });
        });
}

fn compact_button(ui: &mut Ui, label: &str, tip: &str, active: bool) -> bool {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        theme::strong(11.5),
        if active { theme::TEXT } else { theme::TEXT_SOFT },
    );
    let size = Vec2::new(galley.size().x + 14.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    let base = if active {
        Color32::from_rgb(54, 22, 32)
    } else {
        theme::RAISED
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(8), mix(base, theme::HOVER, hover));
    if active {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(1.2_f32, theme::ACCENT),
            StrokeKind::Inside,
        );
    }
    let pos = rect.center() - galley.size() * 0.5;
    ui.painter().galley(pos, galley, theme::TEXT);
    widgets::focus_ring(ui, &resp, rect, 8);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
        .clicked()
}

fn mix_preset_button(
    ui: &mut Ui,
    width: f32,
    title: &str,
    badge: &str,
    active: bool,
    tip: &str,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), title));
    let sel = ui.ctx().animate_bool_responsive(resp.id, active);
    let hover = ui
        .ctx()
        .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
    let base = mix(theme::RAISED, theme::HOVER, hover);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(10),
        mix(base, Color32::from_rgb(54, 22, 32), sel),
    );
    if sel > 0.01 {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(1.5_f32, theme::alpha(theme::ACCENT, sel)),
            StrokeKind::Inside,
        );
    }
    let fg = if ui.is_enabled() {
        mix(theme::TEXT_SOFT, theme::TEXT, sel.max(hover))
    } else {
        theme::TEXT_MUTED
    };
    let badge_fg = if ui.is_enabled() {
        mix(theme::TEXT_MUTED, theme::ACCENT, sel)
    } else {
        theme::TEXT_MUTED
    };
    let title_g = ui
        .painter()
        .layout_no_wrap(title.to_owned(), theme::strong(12.5), fg);
    let badge_g = ui
        .painter()
        .layout_no_wrap(badge.to_owned(), theme::strong(11.5), badge_fg);
    let gap = 5.0;
    let total_w = title_g.size().x + gap + badge_g.size().x;
    let x = rect.center().x - total_w * 0.5;
    let title_w = title_g.size().x;
    let ty = rect.center().y - title_g.size().y * 0.5;
    let by = rect.center().y - badge_g.size().y * 0.5;
    ui.painter().galley(Pos2::new(x, ty), title_g, fg);
    ui.painter()
        .galley(Pos2::new(x + title_w + gap, by), badge_g, badge_fg);
    widgets::focus_ring(ui, &resp, rect, 10);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
        .clicked()
}

fn focus_step_pill(ui: &mut Ui, width: f32, text: &str, aria_label: &str, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(WidgetType::RadioButton, ui.is_enabled(), selected, aria_label)
    });
    let sel = ui.ctx().animate_bool_responsive(resp.id, selected);
    let hover = ui
        .ctx()
        .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
    let base = mix(theme::RAISED, theme::HOVER, hover);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(7),
        mix(base, Color32::from_rgb(54, 22, 32), sel),
    );
    if sel > 0.01 {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(7),
            Stroke::new(1.3_f32, theme::alpha(theme::ACCENT, sel)),
            StrokeKind::Inside,
        );
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        theme::strong(11.5),
        mix(theme::TEXT_SOFT, theme::TEXT, sel.max(hover)),
    );
    widgets::focus_ring(ui, &resp, rect, 7);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(aria_label)
        .clicked()
}

fn info_row(ui: &mut Ui, label: &str, value: &str) {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 16.0), Sense::hover());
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

#[allow(clippy::too_many_arguments)]
fn draw_gauge(
    ui: &Ui,
    center: Pos2,
    radius: f32,
    t: f32,
    color: Color32,
    value: Option<&str>,
    caption: &str,
    live: bool,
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
        theme::strong(20.0),
        if live { theme::TEXT } else { theme::TEXT_MUTED },
    );
    p.text(
        center + Vec2::new(0.0, radius * 0.88),
        Align2::CENTER_CENTER,
        caption,
        theme::body(12.0),
        theme::TEXT_MUTED,
    );
}

//! Headset page: battery, volume, playback mute, Game/Chat mix and headset sounds on the left;
//! the microphone on the right.

use super::theme::{self, icon};
use super::widgets;
use super::{StudioApp, WorkerCommand};
use crate::audio_routing::Routing;
use crate::battery;
use crate::protocol::{
    CHAT_MIX_CENTER, CHAT_MIX_STEP_MAX, CHAT_MIX_STEP_MIN, PromptSoundMode, chat_mix_raw_to_step,
    chat_mix_step_to_raw, format_chat_mix_step,
};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Pos2, Rect, Sense,
    Stroke, Ui, Vec2, WidgetInfo,
};

/// Scroll travel that moves a slider by one step.
const WHEEL_STEP: f32 = 30.0;
/// The headset has 21 volume levels (0..=20), so volume moves in 5 % steps.
const VOLUME_STEP: f32 = 5.0;
/// Windows' Sound settings page, where the default devices are chosen.
pub(super) const SOUND_SETTINGS_URL: &str = "ms-settings:sound";
const ROUTING_ROW_HEIGHT: f32 = 32.0;
const ROUTING_TIP: &str = "The balance mixes voice chat only when Windows plays sound on \
HyperX Cloud Alpha 2 Wireless Game and voice apps use its Chat device.";

/// What the routing row under the balance says.
struct RoutingStatus {
    glyph: &'static str,
    tint: Color32,
    title: &'static str,
    detail: String,
    /// More on hover: what to change.
    tip: &'static str,
}

fn routing_status(routing: Option<&Routing>) -> RoutingStatus {
    let device = |name: &Option<String>| name.as_deref().unwrap_or("another device").to_owned();
    let (glyph, tint, title, detail, tip) = match routing {
        None => (
            icon::INFO,
            theme::TEXT_MUTED,
            "Checking Windows sound",
            "Looking for Game and Chat".to_owned(),
            ROUTING_TIP,
        ),
        Some(Routing::Ok) => (
            icon::CHECK,
            theme::GREEN,
            "Game and Chat are set up",
            "Sound plays on Game, calls on Chat".to_owned(),
            ROUTING_TIP,
        ),
        Some(Routing::ChatUnused { communications }) => (
            icon::WARNING,
            theme::AMBER,
            "Chat is unused",
            format!("Calls go to {}", device(communications)),
            "Voice apps use the default communication device, so the balance cannot reach them. \
             Make HyperX Cloud Alpha 2 Wireless Chat the default communication device.",
        ),
        Some(Routing::NotDefault { playback }) => (
            icon::WARNING,
            theme::AMBER,
            "Game is not the default",
            format!("Sound plays on {}", device(playback)),
            "Make HyperX Cloud Alpha 2 Wireless Game the default device, and its Chat device the \
             default communication device.",
        ),
        Some(Routing::Missing) => (
            icon::WARNING,
            theme::AMBER,
            "Game and Chat not found",
            "Windows lists no headset sound devices".to_owned(),
            "Plug in the base station, or turn its Game and Chat devices back on in Sound settings.",
        ),
        Some(Routing::Unknown) => (
            icon::INFO,
            theme::TEXT_MUTED,
            "Sound routing unknown",
            "Could not read Windows sound devices".to_owned(),
            ROUTING_TIP,
        ),
    };
    RoutingStatus {
        glyph,
        tint,
        title,
        detail,
        tip,
    }
}

impl StudioApp {
    pub(super) fn draw_headset(&mut self, ui: &mut Ui, rect: Rect) {
        let w = (rect.width() - 16.0) * 0.5;
        let left = Rect::from_min_size(rect.min, Vec2::new(w, rect.height()));
        let right = left.translate(Vec2::new(w + 16.0, 0.0));
        widgets::card(ui, left, |ui| self.draw_live_status(ui));
        widgets::card(ui, right, |ui| self.draw_microphone_card(ui));
    }

    fn draw_live_status(&mut self, ui: &mut Ui) {
        let live = self.connected();
        let has_synced = self.has_synced();
        let freshness = self.freshness_label();

        ui.horizontal(|ui| {
            widgets::heading(ui, "Headset");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let tone = if live {
                    widgets::Tone::Good
                } else if has_synced {
                    widgets::Tone::Warn
                } else {
                    widgets::Tone::Neutral
                };
                widgets::pill(ui, &freshness, tone);
            });
        });

        ui.add_space(4.0);
        let full = ui.available_rect_before_wrap();
        let r = (full.width() * 0.1).clamp(34.0, 44.0);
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
        let battery_center = Pos2::new(full.left() + full.width() * 0.25, y);
        draw_gauge(
            ui,
            battery_center,
            r,
            self.battery.value / 100.0,
            color,
            text.as_deref(),
            caption,
            live,
        );
        // How long the charge lasts, level with the volume slider. Known only while discharging.
        if let Some(minutes) = self
            .state
            .battery_minutes_left
            .filter(|_| live && battery.is_some_and(|b| !b.charging))
        {
            let left = format!("About {} left", battery::format_time_left(minutes));
            let at = Rect::from_center_size(
                Pos2::new(battery_center.x, y + r + 20.0),
                Vec2::new((full.width() * 0.5 - 24.0).min(200.0), 24.0),
            );
            let resp = ui.interact(at, ui.id().with("battery-left"), Sense::hover());
            resp.widget_info(|| WidgetInfo::labeled(egui::WidgetType::Label, true, &left));
            ui.painter().text(
                at.center(),
                Align2::CENTER_CENTER,
                &left,
                theme::body(12.5),
                theme::TEXT_SOFT,
            );
            resp.on_hover_text("Estimated from how fast the battery drained since the last charge");
        }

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
        let volume_center = Pos2::new(full.left() + full.width() * 0.75, y);
        draw_gauge(
            ui,
            volume_center,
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
        // The volume slider sits right under its gauge, below the caption.
        let slider = Rect::from_center_size(
            Pos2::new(volume_center.x, y + r + 20.0),
            Vec2::new((full.width() * 0.5 - 24.0).min(200.0), 24.0),
        );
        self.draw_volume_slider(ui, slider, live, show_values);
        ui.add_space(r * 2.0 + 44.0);

        self.draw_playback_mute(ui, live, show_values);
        ui.add_space(8.0);
        self.draw_chat_mix(ui, live, show_values);
        ui.add_space(8.0);
        self.draw_sounds(ui);
    }

    /// Headset volume, the same level the station knob turns. Edits go out through the debounced
    /// `SetAudio` volume path in `tick`.
    fn draw_volume_slider(&mut self, ui: &mut Ui, rect: Rect, live: bool, show_values: bool) {
        let level = self
            .state
            .playback_volume
            .filter(|_| live && show_values)
            .map(|v| v.min(100));
        let interactive = level.is_some();
        let sense = if interactive {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        };
        let resp = ui.interact(rect, ui.id().with("volume"), sense);
        let rail = Rect::from_min_max(
            Pos2::new(rect.left() + 8.0, rect.center().y - 3.0),
            Pos2::new(rect.right() - 8.0, rect.center().y + 3.0),
        );
        let x_of = |percent: f32| egui::remap_clamp(percent, 0.0..=100.0, rail.x_range());

        if let Some(old) = level {
            let mut next = None;
            if resp.is_pointer_button_down_on()
                && let Some(ptr) = resp.interact_pointer_pos()
            {
                if ui.input(|i| i.pointer.primary_pressed()) {
                    resp.request_focus();
                    // Grabbing the thumb keeps its offset; pressing elsewhere moves it there.
                    let offset = x_of(f32::from(old)) - ptr.x;
                    self.volume_grab_offset = if offset.abs() <= 14.0 { offset } else { 0.0 };
                }
                let x = ptr.x + self.volume_grab_offset;
                next = Some(egui::remap_clamp(x, rail.x_range(), 0.0..=100.0));
            }
            if resp.hovered() {
                let travel = ui.input(|i| i.raw_scroll_delta.x + i.raw_scroll_delta.y);
                self.volume_wheel_travel += travel;
                if travel != 0.0 && self.volume_wheel_travel.abs() >= WHEEL_STEP {
                    let from = next.unwrap_or(f32::from(old));
                    next = Some(from + self.volume_wheel_travel.signum() * VOLUME_STEP);
                    self.volume_wheel_travel = 0.0;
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
                let steps = ui.input(|i| {
                    (i.num_presses(Key::ArrowRight) + i.num_presses(Key::ArrowUp)) as f32
                        - (i.num_presses(Key::ArrowLeft) + i.num_presses(Key::ArrowDown)) as f32
                });
                if ui.input(|i| i.key_pressed(Key::Home)) {
                    next = Some(0.0);
                } else if ui.input(|i| i.key_pressed(Key::End)) {
                    next = Some(100.0);
                } else if steps != 0.0 {
                    next = Some(next.unwrap_or(f32::from(old)) + steps * VOLUME_STEP);
                }
            }
            if let Some(next) = next {
                let next = ((next / VOLUME_STEP).round() * VOLUME_STEP).clamp(0.0, 100.0) as u8;
                if next != old {
                    self.state.playback_volume = Some(next);
                    self.gain_dirty_since = Some(self.now);
                    self.last_gain_edit = self.now;
                }
            }
        }

        let shown = self
            .state
            .playback_volume
            .filter(|_| show_values)
            .map(|v| v.min(100));
        resp.widget_info(|| {
            WidgetInfo::slider(interactive, f64::from(shown.unwrap_or(0)), "Headset volume")
        });
        let muted = self.state.playback_muted.filter(|_| show_values) == Some(true);
        let dragging = resp.is_pointer_button_down_on();
        let hot = ui.ctx().animate_bool_responsive(
            resp.id,
            interactive && (resp.hovered() || resp.has_focus() || dragging),
        );
        let p = ui.painter();
        p.rect_filled(rail, CornerRadius::same(3), theme::RAISED);
        if let Some(percent) = shown {
            let value = if dragging {
                f32::from(percent)
            } else {
                self.volume.value
            };
            let thumb = Pos2::new(x_of(value), rail.center().y);
            let fill = if live && !muted {
                theme::ACCENT
            } else {
                theme::TEXT_MUTED
            };
            if thumb.x > rail.left() + 1.0 {
                p.rect_filled(
                    Rect::from_min_max(rail.min, Pos2::new(thumb.x, rail.bottom())),
                    CornerRadius::same(3),
                    fill,
                );
            }
            if live && hot > 0.0 {
                p.circle_filled(thumb, 8.0 + hot * 5.0, theme::alpha(fill, 0.22 * hot));
            }
            p.circle_filled(
                thumb,
                7.5 + hot,
                if live { Color32::WHITE } else { theme::TEXT_MUTED },
            );
        }
        widgets::focus_ring(ui, &resp, rect, 8);
        if interactive {
            let resp = resp.on_hover_cursor(if dragging {
                egui::CursorIcon::ResizeHorizontal
            } else {
                egui::CursorIcon::PointingHand
            });
            if !dragging {
                resp.on_hover_text("Drag, scroll, or use arrow keys. Same as the station knob.");
            }
        } else {
            resp.on_hover_text("Available when the headset is connected");
        }
    }

    fn draw_playback_mute(&mut self, ui: &mut Ui, live: bool, show_values: bool) {
        let known_muted = self.state.playback_muted.filter(|_| show_values);
        let checked = known_muted.unwrap_or(false);
        let interactive = live && known_muted.is_some();
        let (state_text, tone) = match known_muted {
            Some(true) if live => ("Muted", widgets::Tone::Warn),
            Some(false) if live => ("Audible", widgets::Tone::Good),
            Some(true) => ("Muted", widgets::Tone::Neutral),
            Some(false) => ("Audible", widgets::Tone::Neutral),
            None => ("Unknown", widgets::Tone::Neutral),
        };
        widgets::well(ui, |ui| {
            ui.add_enabled_ui(interactive, |ui| {
                if widgets::icon_switch_row(
                    ui,
                    if checked { icon::MUTED } else { icon::VOLUME },
                    if checked { theme::AMBER } else { theme::TEXT_SOFT },
                    "Mute playback",
                    "Silences the headset without changing the volume",
                    checked,
                    |ui| {
                        widgets::pill(ui, state_text, tone);
                    },
                ) {
                    self.set_playback_muted(!checked);
                }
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

        Frame::new()
            .fill(theme::WELL)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    widgets::section(ui, "Game and chat balance");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let center = ui.scope(|ui| {
                            widgets::chip(ui, "Center", "Center balance", interactive, false)
                        });
                        center
                            .response
                            .on_hover_text("Reset balance to Centered (0)");
                        if center.inner {
                            self.set_chat_mix_immediate(CHAT_MIX_CENTER);
                        }
                        let (label, tone) = match current_step {
                            Some(0) if live => (format_chat_mix_step(0), widgets::Tone::Good),
                            Some(step) => (format_chat_mix_step(step), widgets::Tone::Neutral),
                            None => ("Unknown".to_owned(), widgets::Tone::Neutral),
                        };
                        widgets::pill(ui, &label, tone);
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
                            if travel != 0.0 && self.mix_wheel_travel.abs() >= WHEEL_STEP {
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

                // Draw all 11 discrete steps (-5..=+5), highlighting the center.
                for step in CHAT_MIX_STEP_MIN..=CHAT_MIX_STEP_MAX {
                    let x = step_x(step);
                    let is_center = step == 0;
                    let half_h = if is_center { 6.5 } else { 3.5 };
                    let tick_color = if is_center {
                        theme::TEXT_SOFT
                    } else {
                        theme::HOVER
                    };
                    p.vline(
                        x,
                        (track_y - half_h)..=(track_y + half_h),
                        Stroke::new(if is_center { 1.6_f32 } else { 1.0_f32 }, tick_color),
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

                ui.add_space(3.0);
                let asleep = !self.service_down
                    && self.state.connection == crate::ipc::ConnectionState::HeadsetSleeping;
                widgets::note(
                    ui,
                    if interactive {
                        "Drag, scroll, or double-click the slider to center."
                    } else if asleep {
                        "Wake the headset to adjust volume, mute or balance."
                    } else {
                        "Connect the headset to adjust volume, mute or balance."
                    },
                );
                self.draw_audio_routing(ui);
            });
    }

    /// Whether Windows plays sound on Game and sends calls to Chat, which the balance needs.
    /// Read only: the user changes the devices in Sound settings.
    fn draw_audio_routing(&mut self, ui: &mut Ui) {
        let status = routing_status(self.audio_routing.as_ref());
        ui.allocate_ui(Vec2::new(ui.available_width(), ROUTING_ROW_HEIGHT), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let open = ui.scope(|ui| {
                    widgets::chip(ui, "Sound settings", "Open Sound settings", true, false)
                });
                open.response.on_hover_text("Choose the default devices in Windows");
                if open.inner {
                    self.send(WorkerCommand::OpenUrl(SOUND_SETTINGS_URL.to_owned()));
                }

                let w = ui.available_width();
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(w, ROUTING_ROW_HEIGHT), Sense::hover());
                let spoken = format!("{}. {}", status.title, status.detail);
                resp.widget_info(|| WidgetInfo::labeled(egui::WidgetType::Label, true, &spoken));
                widgets::icon_badge(
                    ui.painter(),
                    Pos2::new(rect.left() + 14.0, rect.center().y),
                    status.glyph,
                    status.tint,
                );
                let text_w = w - 38.0;
                let title =
                    widgets::elided(ui, status.title, theme::strong(12.5), theme::TEXT, text_w);
                let detail = widgets::elided(
                    ui,
                    &status.detail,
                    theme::body(12.0),
                    theme::TEXT_MUTED,
                    text_w,
                );
                let top = rect.center().y - (title.size().y + detail.size().y) * 0.5;
                let x = rect.left() + 38.0;
                let below = top + title.size().y;
                ui.painter().galley(Pos2::new(x, top), title, theme::TEXT);
                ui.painter()
                    .galley(Pos2::new(x, below), detail, theme::TEXT_MUTED);
                resp.on_hover_text(format!("{}\n{}", status.detail, status.tip));
            });
        });
    }

    /// Beeps or spoken words for power, mute and low battery, as one compact row.
    fn draw_sounds(&mut self, ui: &mut Ui) {
        widgets::well(ui, |ui| {
            ui.allocate_ui(Vec2::new(ui.available_width(), 34.0), |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (seg, _) = ui.allocate_exact_size(Vec2::new(200.0, 34.0), Sense::hover());
                    let items = [(icon::BELL, "Tones"), (icon::VOICE, "Voice")];
                    let mode = &mut self.state.config.prompt_mode;
                    let selected = usize::from(*mode == PromptSoundMode::Voice);
                    if let Some(i) = widgets::segmented(ui, seg, "prompt-mode", &items, selected) {
                        *mode = if i == 0 {
                            PromptSoundMode::Tone
                        } else {
                            PromptSoundMode::Voice
                        };
                    }
                    let (r, resp) =
                        ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
                    widgets::icon_badge(
                        ui.painter(),
                        Pos2::new(r.left() + 14.0, r.center().y),
                        icon::BELL,
                        theme::TEXT_SOFT,
                    );
                    ui.painter().text(
                        Pos2::new(r.left() + 38.0, r.center().y),
                        Align2::LEFT_CENTER,
                        "Headset sounds",
                        theme::strong(13.0),
                        theme::TEXT,
                    );
                    resp.on_hover_text("What you hear for power, mute and low battery");
                });
            });
        });
    }
}

pub(super) fn info_row(ui: &mut Ui, label: &str, value: &str) {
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

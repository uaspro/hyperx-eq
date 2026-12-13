//! Equalizer page: preset list on the left, headset gain and one directly editable frequency curve
//! on the right.

use super::theme::{self, icon, mix};
use super::widgets::{self, Kind};
use super::{HistoryStep, StudioApp};
use crate::config::{BUILTIN_PRESETS, SavedPreset, normalize_headroom, smooth_curve};
use crate::ipc::SlotSyncStatus;
use crate::protocol::{MAX_GAIN_DB, MIN_GAIN_DB, ONBOARD_EQ_SLOT_COUNT};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Mesh, Pos2, Rect,
    ScrollArea, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, WidgetType,
    epaint::{PathStroke, Vertex},
};

const SLOT_SWATCHES: [(&str, [u8; 3]); 8] = [
    ("Red", [255, 46, 77]),
    ("Amber", [255, 165, 0]),
    ("Green", [0, 255, 70]),
    ("Cyan", [0, 220, 255]),
    ("Blue", [0, 85, 255]),
    ("Violet", [165, 0, 255]),
    ("Pink", [255, 0, 140]),
    ("White", [255, 255, 255]),
];

const FREQ_LABELS: [&str; 10] = [
    "32", "64", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
];

/// Plain-language zones shown above the curve: label, what lives there, first and last band.
const ZONES: [(&str, &str, usize, usize); 3] = [
    ("Bass", "rumble, impact", 0, 2),
    ("Mids", "voices, gunfire", 3, 6),
    ("Treble", "footsteps, detail", 7, 9),
];

const PRESET_PANEL_W: f32 = 264.0;
const GAIN_W: f32 = 60.0;
/// The headset has 21 playback levels, 5% apart.
const GAIN_STEP: f32 = 5.0;
const ROW_H: f32 = 56.0;
const GRID: Color32 = Color32::from_rgb(31, 31, 40);
/// Wheel travel in points that counts as one step, so touchpads do not race through values.
const WHEEL_STEP: f32 = 30.0;

struct PresetRow {
    name: String,
    detail: String,
    gains: [f32; 10],
    builtin: bool,
    /// Built-in preset the user has saved their own version of.
    customized: bool,
}

impl StudioApp {
    pub(super) fn draw_equalizer(&mut self, ui: &mut Ui, rect: Rect) {
        let left = Rect::from_min_size(rect.min, Vec2::new(PRESET_PANEL_W, rect.height()));
        let right = Rect::from_min_max(Pos2::new(left.right() + 16.0, rect.top()), rect.max);
        widgets::card(ui, left, |ui| self.draw_presets(ui));
        widgets::card(ui, right, |ui| self.draw_curve_card(ui));
    }

    fn preset_rows(&self) -> Vec<PresetRow> {
        let saved = &self.state.config.custom_presets;
        let mut rows: Vec<PresetRow> = BUILTIN_PRESETS
            .iter()
            .map(|b| {
                let own = saved.iter().find(|p| p.name.eq_ignore_ascii_case(b.name));
                PresetRow {
                    name: b.name.to_owned(),
                    detail: if own.is_some() {
                        "Your version".to_owned()
                    } else {
                        b.subtitle.to_owned()
                    },
                    gains: own.map_or(b.gains_db, |p| p.gains_db),
                    builtin: true,
                    customized: own.is_some(),
                }
            })
            .collect();
        rows.extend(
            saved
                .iter()
                .filter(|p| !is_builtin(&p.name))
                .map(|p| PresetRow {
                    name: p.name.clone(),
                    detail: "Saved by you".to_owned(),
                    gains: p.gains_db,
                    builtin: false,
                    customized: false,
                }),
        );
        rows
    }

    fn draw_presets(&mut self, ui: &mut Ui) {
        widgets::heading(ui, "Presets");
        ui.add_space(4.0);

        let footer_h = if self.new_preset.is_some() {
            84.0
        } else {
            34.0
        };
        let list_h = (ui.available_height() - footer_h - 12.0).max(ROW_H);
        let rows = self.preset_rows();
        let mut remove: Option<usize> = None;
        let mut choose: Option<usize> = None;

        ScrollArea::vertical()
            .max_height(list_h)
            .min_scrolled_height(list_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let active = rows
                    .iter()
                    .position(|r| r.name.eq_ignore_ascii_case(&self.state.config.preset_name));
                // Highlight glides between rows instead of jumping.
                if let Some(i) = active {
                    let top = ui.cursor().top();
                    let y = ui.ctx().animate_value_with_time(
                        ui.id().with("preset-highlight"),
                        i as f32 * (ROW_H + 2.0),
                        ui.style().animation_time,
                    );
                    ui.painter().rect_filled(
                        Rect::from_min_size(
                            Pos2::new(ui.max_rect().left(), top + y),
                            Vec2::new(ui.available_width(), ROW_H),
                        ),
                        CornerRadius::same(12),
                        theme::RAISED,
                    );
                }
                for (i, row) in rows.iter().enumerate() {
                    match self.preset_row(ui, row, active == Some(i)) {
                        RowClick::None => {}
                        RowClick::Choose => choose = Some(i),
                        RowClick::Remove => remove = Some(i),
                    }
                }
            });

        if let Some(i) = choose {
            self.apply_preset_row(&rows[i]);
        }
        if let Some(i) = remove {
            self.remove_preset_row(&rows[i]);
        }

        let full = ui.max_rect();
        let footer = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - footer_h), full.max);
        widgets::area(ui, footer, |ui| self.draw_new_preset(ui));
    }

    fn preset_row(&self, ui: &mut Ui, row: &PresetRow, active: bool) -> RowClick {
        let (rect, resp) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
        resp.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::SelectableLabel,
                ui.is_enabled(),
                active,
                &row.name,
            )
        });
        let removable = !row.builtin || row.customized;
        let inside = ui.rect_contains_pointer(rect);
        let sel = ui.ctx().animate_bool_responsive(resp.id, active);
        let hover = ui
            .ctx()
            .animate_bool_responsive(resp.id.with("hover"), inside);
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(12),
            theme::alpha(theme::RAISED, hover * 0.6),
        );

        // Miniature of the actual curve, so presets are recognizable without reading.
        let thumb = Rect::from_min_size(rect.min + Vec2::new(10.0, 13.0), Vec2::new(46.0, 30.0));
        let points: Vec<Pos2> = row
            .gains
            .iter()
            .enumerate()
            .map(|(i, g)| {
                Pos2::new(
                    thumb.left() + thumb.width() * i as f32 / 9.0,
                    gain_y(*g, thumb),
                )
            })
            .collect();
        ui.painter().hline(
            thumb.x_range(),
            thumb.center().y,
            Stroke::new(1.0_f32, theme::HOVER),
        );
        ui.painter().add(Shape::line(
            catmull_rom(&points, 5, thumb),
            Stroke::new(2.0_f32, mix(theme::TEXT_MUTED, theme::ACCENT, sel)),
        ));

        let show_action = removable && (inside || active);
        let text_x = thumb.right() + 14.0;
        let text_w = rect.right() - text_x - if show_action { 42.0 } else { 10.0 };
        let name = widgets::elided(
            ui,
            &row.name,
            theme::strong(13.5),
            mix(theme::TEXT_SOFT, theme::TEXT, sel.max(hover)),
            text_w,
        );
        let detail = widgets::elided(
            ui,
            &row.detail,
            theme::body(12.0),
            theme::TEXT_MUTED,
            text_w,
        );
        let top = rect.center().y - (name.size().y + detail.size().y) * 0.5;
        let dy = name.size().y;
        ui.painter()
            .galley(Pos2::new(text_x, top), name, theme::TEXT);
        ui.painter()
            .galley(Pos2::new(text_x, top + dy), detail, theme::TEXT_MUTED);
        widgets::focus_ring(ui, &resp, rect.shrink(3.0), 10);

        if show_action {
            let r = Rect::from_center_size(
                Pos2::new(rect.right() - 23.0, rect.center().y),
                Vec2::splat(32.0),
            );
            let act = ui.interact(r, resp.id.with("remove"), Sense::click());
            let (glyph, label) = if row.builtin {
                (icon::RESTORE, format!("Restore original {}", row.name))
            } else {
                (icon::DELETE, format!("Delete {}", row.name))
            };
            widgets::paint_icon_button(ui, r, &act, glyph, &label);
            if act.on_hover_text(label).clicked() {
                return RowClick::Remove;
            }
        }
        if resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(&row.detail)
            .clicked()
        {
            return RowClick::Choose;
        }
        RowClick::None
    }

    fn apply_preset_row(&mut self, row: &PresetRow) {
        if !self.can_edit_active_slot() {
            return;
        }
        let cfg = &mut self.state.config;
        let lost_edits = cfg.is_current_preset_modified();
        let active_slot = cfg.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        cfg.set_slot_curve(active_slot, &row.name, row.gains);
        cfg.enabled = true;
        if lost_edits {
            self.toast_undo("Unsaved edits dropped");
        }
    }

    fn remove_preset_row(&mut self, row: &PresetRow) {
        let cfg = &mut self.state.config;
        let was_active = cfg.preset_name.eq_ignore_ascii_case(&row.name);
        let was_edited = cfg.is_current_preset_modified();
        cfg.custom_presets
            .retain(|p| !p.name.eq_ignore_ascii_case(&row.name));
        if row.builtin {
            if was_active
                && !was_edited
                && let Some(original) = cfg.saved_gains_for_preset(&row.name)
            {
                cfg.gains_db = original;
            }
            self.toast_undo("Original preset restored");
        } else {
            self.toast_undo("Preset deleted");
        }
    }

    fn draw_new_preset(&mut self, ui: &mut Ui) {
        let Some(mut name) = self.new_preset.take() else {
            if widgets::button(ui, Some(icon::ADD), "Save as new preset", Kind::Quiet)
                .on_hover_text("Keep the current curve under its own name")
                .clicked()
            {
                self.new_preset = Some(self.suggest_preset_name());
                self.focus_new_preset = true;
            }
            return;
        };

        let mut save = false;
        let mut keep_open = true;
        let edit = ui.add(
            egui::TextEdit::singleline(&mut name)
                .id_salt("new-preset-name")
                .font(theme::body(14.0))
                .hint_text("Preset name")
                .char_limit(40)
                .margin(egui::Margin::symmetric(12, 9))
                .desired_width(f32::INFINITY),
        );
        if std::mem::take(&mut self.focus_new_preset) {
            edit.request_focus();
            if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), edit.id) {
                st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(name.chars().count()),
                )));
                st.store(ui.ctx(), edit.id);
            }
        }
        let trimmed = name.trim().to_owned();
        let replaces = self.state.config.saved_gains_for_preset(&trimmed).is_some();
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!trimmed.is_empty(), |ui| {
                let label = if replaces { "Replace" } else { "Save preset" };
                save |= widgets::button(ui, Some(icon::CHECK), label, Kind::Primary).clicked();
            });
            if widgets::button(ui, None, "Cancel", Kind::Quiet).clicked() {
                keep_open = false;
            }
        });
        if edit.lost_focus() {
            save |= ui.input(|i| i.key_pressed(Key::Enter)) && !trimmed.is_empty();
            keep_open &= !ui.input(|i| i.key_pressed(Key::Escape));
        }
        if save {
            let cfg = &mut self.state.config;
            cfg.custom_presets
                .retain(|p| !p.name.eq_ignore_ascii_case(&trimmed));
            cfg.custom_presets.push(SavedPreset {
                name: trimmed.clone(),
                gains_db: cfg.gains_db,
            });
            cfg.preset_name = trimmed.clone();
            self.toast(format!("Saved {trimmed}"));
        } else if keep_open {
            self.new_preset = Some(name);
        }
    }

    fn suggest_preset_name(&self) -> String {
        (1..)
            .map(|n| {
                if n == 1 {
                    "My EQ".to_owned()
                } else {
                    format!("My EQ {n}")
                }
            })
            .find(|n| self.state.config.saved_gains_for_preset(n).is_none())
            .unwrap_or_default()
    }

    pub(super) fn save_active_preset(&mut self) {
        self.state.config.save_current_preset();
        let name = self.state.config.preset_name.clone();
        self.toast(format!("Saved {name}"));
    }

    fn draw_curve_card(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        let slot_strip = Rect::from_min_size(full.min, Vec2::new(full.width(), 60.0));
        let slot_bar = Rect::from_min_size(
            Pos2::new(full.left(), slot_strip.bottom() + 6.0),
            Vec2::new(full.width(), 28.0),
        );
        let mut next_y = slot_bar.bottom() + 8.0;
        let slot_drawer = if self.editing_slot_settings {
            let r = Rect::from_min_size(
                Pos2::new(full.left(), slot_bar.bottom() + 6.0),
                Vec2::new(full.width(), 78.0),
            );
            next_y = r.bottom() + 8.0;
            Some(r)
        } else {
            None
        };
        let top = Rect::from_min_size(Pos2::new(full.left(), next_y), Vec2::new(full.width(), 34.0));
        let tools = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - 34.0), full.max);
        let graph = Rect::from_min_max(
            Pos2::new(full.left(), top.bottom() + 8.0),
            Pos2::new(full.right(), tools.top() - 8.0),
        );
        widgets::area(ui, slot_strip, |ui| self.draw_profile_slots(ui));
        widgets::area(ui, slot_bar, |ui| self.draw_slot_bar(ui));
        if let Some(drawer) = slot_drawer {
            widgets::area(ui, drawer, |ui| self.draw_slot_settings(ui));
        }
        widgets::area(ui, top, |ui| self.draw_curve_header(ui));
        let gain = Rect::from_min_size(graph.min, Vec2::new(GAIN_W, graph.height()));
        let curve = Rect::from_min_max(Pos2::new(gain.right() + 10.0, graph.top()), graph.max);
        widgets::area(ui, gain, |ui| self.draw_gain(ui, gain));
        widgets::area(ui, curve, |ui| self.draw_curve(ui, curve));
        widgets::area(ui, tools, |ui| self.draw_curve_tools(ui));
    }

    fn draw_profile_slots(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        let gap = 8.0;
        let card_w = (full.width() - gap * (ONBOARD_EQ_SLOT_COUNT as f32 - 1.0))
            / ONBOARD_EQ_SLOT_COUNT as f32;
        let live = self.connected();
        let confirmed_active = self
            .state
            .onboard_profiles
            .as_ref()
            .and_then(|p| p.confirmed_active_slot)
            .filter(|_| live);
        let selected_slot = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);

        let mut pick_slot: Option<u8> = None;
        for idx in 1..=ONBOARD_EQ_SLOT_COUNT as u8 {
            let i = idx as usize - 1;
            let rect = Rect::from_min_size(
                Pos2::new(full.left() + i as f32 * (card_w + gap), full.top()),
                Vec2::new(card_w, full.height()),
            );
            let status = self.slot_status(idx);
            let is_selected = selected_slot == idx;
            let is_confirmed_active = confirmed_active == Some(idx);
            let slot_name = self.state.config.slot_name(idx);
            let color_rgb = self.state.config.slot_color(idx);
            let accent = Color32::from_rgb(color_rgb[0], color_rgb[1], color_rgb[2]);
            let disabled = matches!(status, SlotSyncStatus::Unsupported | SlotSyncStatus::Invalid);

            let sense = if disabled {
                Sense::hover()
            } else {
                Sense::click()
            };
            let resp = ui.interact(rect, ui.id().with(("profile-slot", idx)), sense);
            let label = format!("Slot {idx}");
            resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, !disabled, &label));

            let hover = ui
                .ctx()
                .animate_bool_responsive(resp.id.with("hover"), !disabled && resp.hovered());
            let sel = ui.ctx().animate_bool_responsive(resp.id, is_selected);
            let bg = mix(
                theme::WELL,
                theme::RAISED,
                (sel * 0.85 + hover * 0.35).clamp(0.0, 1.0),
            );
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(12), bg);
            if sel > 0.01 {
                p.rect_stroke(
                    rect,
                    CornerRadius::same(12),
                    Stroke::new(
                        1.5_f32,
                        theme::alpha(if disabled { theme::AMBER } else { accent }, sel),
                    ),
                    StrokeKind::Inside,
                );
            } else {
                p.rect_stroke(
                    rect,
                    CornerRadius::same(12),
                    Stroke::new(1.0_f32, theme::LINE),
                    StrokeKind::Inside,
                );
            }

            // Per-slot indicator color bar on the left edge.
            let bar = Rect::from_min_max(
                Pos2::new(rect.left() + 6.0, rect.top() + 10.0),
                Pos2::new(rect.left() + 10.0, rect.bottom() - 10.0),
            );
            p.rect_filled(
                bar,
                CornerRadius::same(2),
                if disabled || status == SlotSyncStatus::Unknown {
                    theme::alpha(accent, 0.35)
                } else {
                    accent
                },
            );

            // Top row: "Slot N" and status pill (Active / Synced / Pending / Bypassed / Unknown / Invalid / Unsupported).
            let (badge_text, badge_fg, badge_bg) = match status {
                SlotSyncStatus::Pending => (
                    "Pending",
                    theme::AMBER,
                    Color32::from_rgb(46, 36, 22),
                ),
                SlotSyncStatus::Bypassed => (
                    "Bypassed",
                    theme::AMBER,
                    Color32::from_rgb(46, 36, 22),
                ),
                SlotSyncStatus::Invalid => (
                    "Invalid",
                    theme::ACCENT,
                    Color32::from_rgb(54, 22, 32),
                ),
                SlotSyncStatus::Unsupported => (
                    "Unsupported",
                    theme::TEXT_MUTED,
                    theme::RAISED,
                ),
                SlotSyncStatus::Unknown => (
                    if is_selected { "Selected" } else { "Unknown" },
                    theme::TEXT_MUTED,
                    theme::RAISED,
                ),
                SlotSyncStatus::Synced => {
                    if is_confirmed_active {
                        ("Active", theme::GREEN, Color32::from_rgb(20, 40, 32))
                    } else if is_selected {
                        ("Selected", theme::TEXT, theme::HOVER)
                    } else {
                        ("Synced", theme::TEXT_SOFT, theme::RAISED)
                    }
                }
            };

            let inner_left = bar.right() + 8.0;
            let inner_right = rect.right() - 8.0;
            p.text(
                Pos2::new(inner_left, rect.top() + 14.0),
                Align2::LEFT_CENTER,
                &label,
                theme::strong(11.5),
                if is_selected {
                    theme::TEXT
                } else {
                    theme::TEXT_SOFT
                },
            );

            let badge_galley =
                p.layout_no_wrap(badge_text.to_owned(), theme::strong(10.5), badge_fg);
            let badge_size = badge_galley.size() + Vec2::new(10.0, 4.0);
            let badge_rect = Rect::from_min_size(
                Pos2::new(inner_right - badge_size.x, rect.top() + 6.0),
                badge_size,
            );
            p.rect_filled(badge_rect, CornerRadius::same(7), badge_bg);
            p.galley(
                badge_rect.center() - badge_galley.size() * 0.5,
                badge_galley,
                badge_fg,
            );

            // Bottom row: slot profile name + miniature curve preview.
            let thumb = Rect::from_min_size(
                Pos2::new(inner_right - 40.0, rect.bottom() - 25.0),
                Vec2::new(40.0, 18.0),
            );
            let name_w = (thumb.left() - inner_left - 6.0).max(20.0);
            let name_galley = widgets::elided(
                ui,
                &slot_name,
                theme::strong(12.5),
                if disabled {
                    theme::TEXT_MUTED
                } else {
                    theme::TEXT
                },
                name_w,
            );
            p.galley(
                Pos2::new(inner_left, rect.bottom() - 16.0 - name_galley.size().y * 0.5),
                name_galley,
                theme::TEXT,
            );

            // Miniature curve: hardware gains if known, else desired gains (dimmed when unknown).
            let hw_gains = self
                .state
                .onboard_profiles
                .as_ref()
                .and_then(|pr| pr.slots[i].hardware_gains_db);
            let desired_gains = self.state.config.slot_desired_gains(idx);
            let preview_gains = if is_selected {
                Some(self.state.config.gains_db)
            } else {
                desired_gains.or(hw_gains)
            };
            p.hline(
                thumb.x_range(),
                thumb.center().y,
                Stroke::new(1.0_f32, theme::LINE),
            );
            if let Some(gains) = preview_gains {
                let pts: Vec<Pos2> = gains
                    .iter()
                    .enumerate()
                    .map(|(bi, g)| {
                        Pos2::new(
                            thumb.left() + thumb.width() * bi as f32 / 9.0,
                            gain_y(*g, thumb),
                        )
                    })
                    .collect();
                let line_col = if disabled || status == SlotSyncStatus::Unknown {
                    theme::TEXT_MUTED
                } else if is_selected {
                    accent
                } else {
                    mix(theme::TEXT_SOFT, accent, 0.55)
                };
                p.add(Shape::line(
                    catmull_rom(&pts, 4, thumb),
                    Stroke::new(1.8_f32, line_col),
                ));
            }

            widgets::focus_ring(ui, &resp, rect.shrink(1.0), 12);

            let tip = match status {
                SlotSyncStatus::Invalid | SlotSyncStatus::Unsupported => self
                    .state
                    .onboard_profiles
                    .as_ref()
                    .and_then(|pr| pr.slots[i].error.clone())
                    .unwrap_or_else(|| format!("Slot {idx} is unavailable")),
                SlotSyncStatus::Pending => {
                    format!("Slot {idx} ({slot_name}) — edits waiting to write to headset")
                }
                SlotSyncStatus::Bypassed => {
                    format!("Slot {idx} ({slot_name}) — EQ bypassed (stored curve preserved)")
                }
                SlotSyncStatus::Unknown => {
                    format!("Slot {idx} ({slot_name}) — not yet read from headset")
                }
                SlotSyncStatus::Synced if is_confirmed_active => {
                    format!("Slot {idx} ({slot_name}) — active on headset")
                }
                SlotSyncStatus::Synced => {
                    format!("Switch headset to Slot {idx} ({slot_name}) without rewriting flash")
                }
            };
            let resp = if disabled {
                resp
            } else {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            };
            if resp.on_hover_text(tip).clicked() && !disabled {
                pick_slot = Some(idx);
            }
        }

        if let Some(slot) = pick_slot {
            self.select_profile_slot(slot);
        }
    }

    fn draw_slot_bar(&mut self, ui: &mut Ui) {
        let active_slot = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let color_rgb = self.state.config.slot_color(active_slot);
        let active_color = Color32::from_rgb(color_rgb[0], color_rgb[1], color_rgb[2]);
        let write_block = self
            .state
            .onboard_profiles
            .as_ref()
            .and_then(|p| p.write_block_reason.clone());

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if self.editing_slot_settings {
                "Done"
            } else {
                "Slot settings"
            };
            if slot_bar_button(
                ui,
                label,
                if self.editing_slot_settings {
                    "Close slot name, color, and backup settings"
                } else {
                    "Rename slot, pick indicator color, or restore original backup"
                },
                self.editing_slot_settings,
            ) {
                self.editing_slot_settings = !self.editing_slot_settings;
                if !self.editing_slot_settings {
                    self.confirm_restore_backup = false;
                }
            }
            let (dot_r, dot_resp) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
            ui.painter().circle_filled(dot_r.center(), 5.0, active_color);
            dot_resp.on_hover_text(format!("Slot {active_slot} indicator color"));

            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let locked = self.state.config.lock_active_profile;
                if widgets::toggle(ui, locked, "Lock active profile") {
                    self.state.config.lock_active_profile = !locked;
                }
                ui.label(
                    egui::RichText::new(if locked {
                        "Profile locked"
                    } else {
                        "Follow station wheel"
                    })
                    .font(theme::strong(12.5))
                    .color(if locked {
                        theme::AMBER
                    } else {
                        theme::TEXT_SOFT
                    }),
                )
                .on_hover_text(if locked {
                    "Locked: physical station wheel changes are restored back to this slot."
                } else {
                    "Following: turning the station wheel switches the active profile in the app."
                });

                if let Some(reason) = write_block {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("{} Curves protected", icon::WARNING))
                            .font(theme::body(12.0))
                            .color(theme::AMBER),
                    )
                    .on_hover_text(reason);
                }
            });
        });
    }

    fn draw_slot_settings(&mut self, ui: &mut Ui) {
        let active_slot = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let mut slot_name = self.state.config.slot_name(active_slot);
        let mut color = self.state.config.slot_color(active_slot);
        let backup_info = self
            .state
            .onboard_profiles
            .as_ref()
            .and_then(|p| p.backup.clone());
        let live = self.connected();

        Frame::new()
            .fill(theme::WELL)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                // Row 1: Slot name + indicator color swatches + custom picker.
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Slot {active_slot} name"))
                            .font(theme::strong(12.0))
                            .color(theme::TEXT_SOFT),
                    );
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut slot_name)
                            .id_salt(("slot-name", active_slot))
                            .font(theme::body(12.5))
                            .char_limit(32)
                            .margin(egui::Margin::symmetric(8, 4))
                            .desired_width(136.0),
                    );
                    if edit.changed() {
                        self.state.config.set_slot_name(active_slot, &slot_name);
                    }

                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Color")
                            .font(theme::strong(12.0))
                            .color(theme::TEXT_SOFT),
                    );
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (name, rgb) in SLOT_SWATCHES {
                        let fill = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                        let selected = color == rgb;
                        let (r, resp) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                        let aria = format!("Slot color {name}");
                        resp.widget_info(|| {
                            WidgetInfo::selected(
                                WidgetType::RadioButton,
                                ui.is_enabled(),
                                selected,
                                &aria,
                            )
                        });
                        ui.painter().circle_filled(r.center(), 7.0, fill);
                        if selected {
                            ui.painter().circle_stroke(
                                r.center(),
                                9.0,
                                Stroke::new(1.8_f32, theme::TEXT),
                            );
                        }
                        widgets::focus_ring(ui, &resp, r, 6);
                        if resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(aria)
                            .clicked()
                        {
                            color = rgb;
                            self.state.config.set_slot_color(active_slot, color);
                        }
                    }
                    ui.spacing_mut().interact_size = Vec2::new(28.0, 20.0);
                    if ui
                        .color_edit_button_srgb(&mut color)
                        .on_hover_text("Pick custom slot indicator color")
                        .changed()
                    {
                        self.state.config.set_slot_color(active_slot, color);
                    }
                });

                // Row 2: Per-device backup status + deliberate two-step restore.
                ui.horizontal(|ui| {
                    let backup_text = match &backup_info {
                        Some(b) => format!(
                            "Original backup saved ({} slots · device {})",
                            b.slot_count, b.device_tag
                        ),
                        None => "Original headset curves are backed up automatically before the first write.".to_owned(),
                    };
                    let max_w = (ui.available_width() - 180.0).max(80.0);
                    let galley =
                        widgets::elided(ui, &backup_text, theme::body(12.0), theme::TEXT_MUTED, max_w);
                    ui.label(galley);

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_restore = live && backup_info.is_some();
                        if self.confirm_restore_backup && can_restore {
                            if slot_bar_button(
                                ui,
                                "Cancel",
                                "Cancel backup restore",
                                false,
                            ) {
                                self.confirm_restore_backup = false;
                            }
                            if slot_bar_button(
                                ui,
                                "Confirm restore",
                                "Overwrite headset slots with this device's saved pre-overwrite backup",
                                true,
                            ) {
                                self.restore_onboard_backup();
                            }
                        } else {
                            ui.add_enabled_ui(can_restore, |ui| {
                                if slot_bar_button(
                                    ui,
                                    "Restore backup",
                                    if can_restore {
                                        "Restore this headset's original pre-overwrite onboard EQ curves"
                                    } else {
                                        "Available when connected and a backup has been saved for this headset"
                                    },
                                    false,
                                ) {
                                    self.confirm_restore_backup = true;
                                }
                            });
                        }
                    });
                });
            });
    }

    fn draw_curve_header(&mut self, ui: &mut Ui) {
        let edited = self.state.config.is_current_preset_modified();
        let t = ui
            .ctx()
            .animate_bool_responsive(ui.id().with("edited"), edited);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let on = self.state.config.enabled;
            if widgets::toggle(ui, on, "Equalizer") {
                self.state.config.enabled = !on;
            }
            ui.label(
                egui::RichText::new(if on { "EQ on" } else { "EQ off" })
                    .font(theme::strong(13.0))
                    .color(if on { theme::TEXT } else { theme::TEXT_MUTED }),
            );
            ui.add_space(6.0);
            if widgets::icon_button(
                ui,
                icon::REDO,
                "Redo (Ctrl+Y)",
                self.active_eq_history().can_redo(),
            )
            .clicked()
            {
                self.pending_step = Some(HistoryStep::Redo);
            }
            if widgets::icon_button(
                ui,
                icon::UNDO,
                "Undo (Ctrl+Z)",
                self.active_eq_history().can_undo(),
            )
            .clicked()
            {
                self.pending_step = Some(HistoryStep::Undo);
            }
            if edited {
                ui.add_space(6.0);
                ui.scope(|ui| {
                    ui.multiply_opacity(t);
                    let saved = self
                        .state
                        .config
                        .saved_gains_for_preset(&self.state.config.preset_name);
                    if widgets::button(ui, None, "Save", Kind::Primary)
                        .on_hover_text("Update this preset (Ctrl+S)")
                        .clicked()
                    {
                        self.save_active_preset();
                    }
                    if let Some(saved) = saved
                        && widgets::button(ui, None, "Discard", Kind::Quiet)
                            .on_hover_text("Go back to the saved curve")
                            .clicked()
                    {
                        self.state.config.gains_db = saved;
                    }
                });
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let dot = if edited { 16.0 } else { 0.0 };
                let name = widgets::elided(
                    ui,
                    &self.state.config.preset_name,
                    theme::strong(20.0),
                    theme::TEXT,
                    ui.available_width() - dot,
                );
                ui.label(name);
                if edited {
                    let (r, resp) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter()
                        .circle_filled(r.center(), 3.5 * t, theme::AMBER);
                    resp.on_hover_text("Unsaved changes");
                }
            });
        });
    }

    fn draw_curve_tools(&mut self, ui: &mut Ui) {
        let editable = self.can_edit_active_slot();
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let gains = self.state.config.gains_db;
            let mut next = gains;
            ui.add_enabled_ui(editable, |ui| {
                if widgets::button(ui, None, "Reset to flat", Kind::Quiet)
                    .on_hover_text("Set every band to 0 dB")
                    .clicked()
                {
                    next = [0.0; 10];
                }
                if widgets::button(ui, None, "Center", Kind::Quiet)
                    .on_hover_text(
                        "Shift the whole curve around 0 dB. Same tone, less risk of clipping.",
                    )
                    .clicked()
                {
                    next = normalize_headroom(&gains);
                }
                if widgets::button(ui, None, "Smooth", Kind::Quiet)
                    .on_hover_text("Soften sharp jumps between neighboring bands")
                    .clicked()
                {
                    next = smooth_curve(&gains, 0.22);
                }
            });
            if next != gains {
                self.state.config.gains_db = next;
                self.state.config.enabled = true;
                self.curve.start_wave();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let hint = if editable {
                    "Drag a point. Scroll to fine-tune. Double-click to reset."
                } else {
                    "Read-only: existing curves are protected until slot validation succeeds."
                };
                let w = ui.available_width();
                let galley = widgets::elided(ui, hint, theme::body(12.5), theme::TEXT_MUTED, w);
                if !galley.elided {
                    ui.label(galley);
                }
            });
        });
    }

    /// Hardware playback level of the headset, the same one the station knob turns.
    fn draw_gain(&mut self, ui: &mut Ui, rect: Rect) {
        let level = self.state.playback_volume.filter(|_| self.connected());
        let plot = plot_rect(rect, 0.0);
        let track = plot.shrink2(Vec2::new(0.0, 12.0));
        let y_of = |percent: f32| egui::remap_clamp(percent, 0.0..=100.0, track.bottom()..=track.top());
        let sense = if level.is_some() {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        };
        let resp = ui.interact(rect, ui.id().with("gain"), sense);
        resp.widget_info(|| {
            WidgetInfo::slider(level.is_some(), level.unwrap_or(0) as f64, "Headset gain")
        });

        if let Some(old) = level {
            let mut next = old as f32;
            if resp.is_pointer_button_down_on()
                && let Some(ptr) = resp.interact_pointer_pos()
            {
                if ui.input(|i| i.pointer.primary_pressed()) {
                    resp.request_focus();
                    // Grabbing the thumb keeps its offset; pressing elsewhere moves it there.
                    let offset = y_of(next) - ptr.y;
                    self.grab_offset = if offset.abs() <= 14.0 { offset } else { 0.0 };
                }
                let y = ptr.y + self.grab_offset;
                next = egui::remap_clamp(y, track.top()..=track.bottom(), 100.0..=0.0);
            }
            if resp.hovered() {
                let travel = ui.input(|i| i.raw_scroll_delta.x + i.raw_scroll_delta.y);
                self.wheel_travel += travel;
                if travel != 0.0 && self.wheel_travel.abs() >= WHEEL_STEP {
                    next += self.wheel_travel.signum() * GAIN_STEP;
                    self.wheel_travel = 0.0;
                }
            }
            if resp.has_focus() {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        resp.id,
                        egui::EventFilter {
                            vertical_arrows: true,
                            ..Default::default()
                        },
                    );
                });
                next += GAIN_STEP
                    * ui.input(|i| {
                        i.num_presses(Key::ArrowUp) as f32 - i.num_presses(Key::ArrowDown) as f32
                    });
            }
            let next = ((next / GAIN_STEP).round() * GAIN_STEP).clamp(0.0, 100.0) as u8;
            if next != old {
                self.state.playback_volume = Some(next);
                self.gain_dirty_since = Some(self.now);
                self.last_gain_edit = self.now;
            }
        }

        let level = level.and(self.state.playback_volume);
        let muted = self.state.playback_muted == Some(true);
        let hot = ui.ctx().animate_bool_responsive(
            resp.id,
            level.is_some() && (resp.hovered() || resp.has_focus()),
        );
        let painter = ui.painter();
        let x = rect.center().x;
        painter.rect_filled(
            Rect::from_min_max(rect.min, plot.max),
            CornerRadius::same(12),
            theme::WELL,
        );
        painter.text(
            Pos2::new(x, rect.top() + 9.0),
            Align2::CENTER_TOP,
            "Gain",
            theme::strong(12.5),
            theme::TEXT_SOFT,
        );
        let rail = Rect::from_x_y_ranges(x - 3.0..=x + 3.0, track.y_range());
        painter.rect_filled(rail, CornerRadius::same(3), theme::RAISED);
        if let Some(level) = level {
            let color = if muted {
                theme::TEXT_MUTED
            } else {
                theme::ACCENT
            };
            let shown = if resp.is_pointer_button_down_on() {
                level as f32
            } else {
                self.volume.value
            };
            let thumb = Pos2::new(x, y_of(shown));
            painter.rect_filled(
                Rect::from_min_max(Pos2::new(rail.left(), thumb.y), rail.max),
                CornerRadius::same(3),
                color,
            );
            painter.circle_filled(thumb, 8.0 + hot * 6.0, theme::alpha(color, 0.22 * hot));
            painter.circle_filled(thumb, 8.0 + hot, Color32::WHITE);
        }
        painter.text(
            Pos2::new(x, plot.bottom() + 18.0),
            Align2::CENTER_CENTER,
            level.map_or("--".to_owned(), |v| format!("{v}%")),
            theme::strong(14.0),
            if level.is_some() && !muted {
                theme::TEXT
            } else {
                theme::TEXT_MUTED
            },
        );
        painter.text(
            Pos2::new(x, plot.bottom() + 38.0),
            Align2::CENTER_CENTER,
            if muted { "Muted" } else { "Headset" },
            theme::body(11.5),
            if muted { theme::AMBER } else { theme::TEXT_MUTED },
        );
        widgets::focus_ring(ui, &resp, Rect::from_min_max(rect.min, plot.max).shrink(3.0), 10);
        if !resp.is_pointer_button_down_on() {
            resp.on_hover_text(if level.is_some() {
                "Overall loudness, set inside the headset. Same as the station knob."
            } else {
                "Available when the headset is connected"
            });
        }
    }

    fn draw_curve(&mut self, ui: &mut Ui, rect: Rect) {
        let plot = plot_rect(rect, 34.0);
        let col_w = plot.width() / 10.0;
        let band_x = |i: usize| plot.left() + (i as f32 + 0.5) * col_w;
        let painter = ui.painter().clone();

        for (n, (label, detail, first, last)) in ZONES.iter().enumerate() {
            let zone = Rect::from_min_max(
                Pos2::new(plot.left() + *first as f32 * col_w, rect.top()),
                Pos2::new(plot.left() + (*last + 1) as f32 * col_w, plot.bottom()),
            );
            painter.rect_filled(
                zone,
                CornerRadius {
                    nw: if n == 0 { 12 } else { 0 },
                    sw: if n == 0 { 12 } else { 0 },
                    ne: if n == 2 { 12 } else { 0 },
                    se: if n == 2 { 12 } else { 0 },
                },
                if n == 1 {
                    Color32::from_rgb(17, 17, 23)
                } else {
                    theme::WELL
                },
            );
            let title =
                painter.layout_no_wrap((*label).to_owned(), theme::strong(12.5), theme::TEXT_SOFT);
            let x = zone.left() + 12.0;
            let title_w = title.size().x;
            painter.galley(Pos2::new(x, rect.top() + 9.0), title, theme::TEXT_SOFT);
            let detail = widgets::elided(
                ui,
                detail,
                theme::body(12.0),
                theme::TEXT_MUTED,
                zone.width() - title_w - 32.0,
            );
            if !detail.elided {
                painter.galley(
                    Pos2::new(x + title_w + 8.0, rect.top() + 9.5),
                    detail,
                    theme::TEXT_MUTED,
                );
            }
        }

        let inner = plot.shrink2(Vec2::new(0.0, 12.0));
        for db in [8, 4, 0, -4, -8] {
            let y = gain_y(db as f32, inner);
            painter.hline(
                plot.x_range(),
                y,
                Stroke::new(1.0_f32, if db == 0 { theme::HOVER } else { GRID }),
            );
            painter.text(
                Pos2::new(plot.left() - 10.0, y),
                Align2::RIGHT_CENTER,
                if db > 0 {
                    format!("+{db}")
                } else {
                    db.to_string()
                },
                theme::body(11.5),
                theme::TEXT_MUTED,
            );
        }

        // Input first, so the curve painted below already reflects this frame's edit.
        let mut hot = [0.0f32; 10];
        let mut dragging: Option<usize> = None;
        for (i, slot) in hot.iter_mut().enumerate() {
            let column = Rect::from_min_max(
                Pos2::new(plot.left() + i as f32 * col_w, plot.top()),
                Pos2::new(plot.left() + (i + 1) as f32 * col_w, rect.bottom()),
            );
            let resp = ui.interact(column, ui.id().with(("band", i)), Sense::click_and_drag());
            let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if resp.is_pointer_button_down_on() {
                dragging = Some(i);
            }
            self.edit_band(ui, &resp, i, inner);
            let gain = self.state.config.gains_db[i];
            resp.widget_info(|| {
                WidgetInfo::slider(
                    ui.is_enabled(),
                    gain as f64,
                    format!("{} Hz", FREQ_LABELS[i]),
                )
            });
            let active = resp.hovered() || resp.has_focus() || dragging == Some(i);
            *slot = ui.ctx().animate_bool_responsive(resp.id, active);
        }

        let en = self.curve.enabled.value;
        let shown = self.curve.gains();
        let nodes: Vec<Pos2> = (0..10)
            .map(|i| Pos2::new(band_x(i), gain_y(shown[i], inner)))
            .collect();
        let zero_y = gain_y(0.0, inner);

        for (i, h) in hot.iter().enumerate() {
            let x = band_x(i);
            painter.rect_filled(
                Rect::from_x_y_ranges(x - 1.0..=x + 1.0, inner.y_range()),
                CornerRadius::same(1),
                mix(GRID, theme::HOVER, *h),
            );
        }

        // While the EQ is off the headset plays flat: the live line sinks to 0 dB and the preset
        // stays visible as a faint outline that is still editable.
        if en < 0.99 {
            painter.add(Shape::line(
                edge_to_edge(&nodes, inner),
                Stroke::new(1.5_f32, theme::alpha(theme::TEXT_MUTED, (1.0 - en) * 0.7)),
            ));
        }
        let live: Vec<Pos2> = nodes
            .iter()
            .map(|p| Pos2::new(p.x, zero_y + (p.y - zero_y) * en))
            .collect();
        paint_curve(
            &painter,
            &edge_to_edge(&live, inner),
            inner,
            zero_y,
            en,
            self.curve.pulse(),
        );

        for (i, &p) in nodes.iter().enumerate() {
            let h = hot[i];
            let color = curve_color(p.x, inner, en);
            if h > 0.0 {
                widgets::glow(&painter, p, 22.0 * h, theme::alpha(color, 0.55 * h));
            }
            painter.circle_filled(p, 7.0 + 2.5 * h, color);
            painter.circle_filled(
                p,
                4.0 + 1.5 * h,
                mix(theme::WELL, Color32::WHITE, 0.15 + 0.85 * h),
            );

            let gain = self.state.config.gains_db[i];
            painter.text(
                Pos2::new(p.x, plot.bottom() + 18.0),
                Align2::CENTER_CENTER,
                format_gain(gain),
                theme::strong(14.0),
                mix(
                    if self.state.config.enabled {
                        theme::TEXT
                    } else {
                        theme::TEXT_MUTED
                    },
                    color,
                    h,
                ),
            );
            painter.text(
                Pos2::new(p.x, plot.bottom() + 38.0),
                Align2::CENTER_CENTER,
                format!("{} Hz", FREQ_LABELS[i]),
                theme::body(11.5),
                mix(theme::TEXT_MUTED, theme::TEXT, h),
            );
        }

        if let Some(i) = dragging {
            let p = nodes[i];
            let text = painter.layout_no_wrap(
                format!("{} dB", format_gain(self.state.config.gains_db[i])),
                theme::strong(13.0),
                theme::BG,
            );
            let size = text.size() + Vec2::new(18.0, 10.0);
            let above = p.y - 32.0 > inner.top();
            let center = Pos2::new(
                p.x.clamp(
                    plot.left() + size.x * 0.5 + 2.0,
                    plot.right() - size.x * 0.5 - 2.0,
                ),
                if above { p.y - 30.0 } else { p.y + 30.0 },
            );
            let bubble = Rect::from_center_size(center, size);
            painter.rect_filled(bubble, CornerRadius::same(8), theme::TEXT);
            painter.galley(center - text.size() * 0.5, text, theme::BG);
        }
    }

    fn edit_band(&mut self, ui: &Ui, resp: &egui::Response, i: usize, plot: Rect) {
        if !self.can_edit_active_slot() {
            return;
        }
        let old = self.state.config.gains_db[i];
        let mut gain = old;
        let shift = ui.input(|inp| inp.modifiers.shift);

        if resp.double_clicked() {
            gain = 0.0;
        } else if resp.is_pointer_button_down_on()
            && let Some(ptr) = resp.interact_pointer_pos()
        {
            if ui.input(|inp| inp.pointer.primary_pressed()) {
                resp.request_focus();
                // Grabbing the point keeps its offset; pressing elsewhere moves it to the pointer.
                let node_y = gain_y(old, plot);
                self.grab_offset = if (node_y - ptr.y).abs() <= 18.0 {
                    node_y - ptr.y
                } else {
                    0.0
                };
            }
            let grabbed_in_place =
                self.grab_offset != 0.0 && !ui.input(|inp| inp.pointer.is_decidedly_dragging());
            if !grabbed_in_place {
                gain = gain_at(ptr.y + self.grab_offset, plot);
                // Light magnet at 0 dB; Shift turns it off for exact values.
                if !shift && gain.abs() < 0.25 {
                    gain = 0.0;
                }
            }
        }

        if resp.hovered() {
            // egui reports Shift+wheel as horizontal scroll, so both axes count.
            let travel = ui.input(|inp| inp.raw_scroll_delta.x + inp.raw_scroll_delta.y);
            if travel != 0.0 {
                self.wheel_travel += travel;
                let steps = (self.wheel_travel / WHEEL_STEP).trunc();
                if steps != 0.0 {
                    self.wheel_travel = 0.0;
                    gain = old + steps.signum() * if shift { 0.1 } else { 0.5 };
                }
            }
        }

        if resp.has_focus() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    resp.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let steps = ui.input(|inp| {
                inp.num_presses(Key::ArrowUp) as f32 - inp.num_presses(Key::ArrowDown) as f32
            });
            if steps != 0.0 {
                gain = old + steps * if shift { 0.1 } else { 0.5 };
            }
        }

        let gain = (gain.clamp(MIN_GAIN_DB, MAX_GAIN_DB) * 10.0).round() / 10.0;
        // Imported presets carry more decimals than the hardware uses; only real moves count.
        if (gain - old).abs() >= 0.05 {
            self.state.config.gains_db[i] = gain;
            self.state.config.enabled = true;
            self.edit_tag = Some(i);
            if resp.is_pointer_button_down_on() {
                self.curve.snap(i, gain);
            }
        }
    }
}

enum RowClick {
    None,
    Choose,
    Remove,
}

fn slot_bar_button(ui: &mut Ui, label: &str, tip: &str, active: bool) -> bool {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        theme::strong(11.5),
        if active { theme::TEXT } else { theme::TEXT_SOFT },
    );
    let size = Vec2::new(galley.size().x + 16.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    let hover = ui
        .ctx()
        .animate_bool_responsive(resp.id, ui.is_enabled() && resp.hovered());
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
    let fg = if ui.is_enabled() {
        theme::TEXT
    } else {
        theme::TEXT_MUTED
    };
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, fg);
    widgets::focus_ring(ui, &resp, rect, 8);
    let resp = if ui.is_enabled() {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    resp.on_hover_text(tip).clicked()
}

fn is_builtin(name: &str) -> bool {
    BUILTIN_PRESETS
        .iter()
        .any(|b| b.name.eq_ignore_ascii_case(name))
}

/// Space for the sliders: zone titles go above it, values and labels below.
fn plot_rect(rect: Rect, axis_w: f32) -> Rect {
    Rect::from_min_max(
        rect.min + Vec2::new(axis_w, 34.0),
        rect.max - Vec2::new(0.0, 52.0),
    )
}

fn format_gain(gain: f32) -> String {
    let g = (gain * 10.0).round() / 10.0;
    if g == 0.0 {
        "0.0".to_owned()
    } else {
        format!("{g:+.1}")
    }
}

fn gain_y(db: f32, plot: Rect) -> f32 {
    egui::remap_clamp(db, MIN_GAIN_DB..=MAX_GAIN_DB, plot.bottom()..=plot.top())
}

fn gain_at(y: f32, plot: Rect) -> f32 {
    egui::remap_clamp(y, plot.top()..=plot.bottom(), MAX_GAIN_DB..=MIN_GAIN_DB)
}

fn curve_color(x: f32, plot: Rect, enabled: f32) -> Color32 {
    let t = ((x - plot.left()) / plot.width()).clamp(0.0, 1.0);
    mix(
        theme::TEXT_MUTED,
        mix(theme::ACCENT, theme::EMBER, t),
        enabled,
    )
}

/// Spline through the band points, held level out to both plot edges.
fn edge_to_edge(nodes: &[Pos2], plot: Rect) -> Vec<Pos2> {
    let mut line = catmull_rom(nodes, 16, plot);
    if let (Some(a), Some(b)) = (line.first().copied(), line.last().copied()) {
        line.insert(0, Pos2::new(plot.left(), a.y));
        line.push(Pos2::new(plot.right(), b.y));
    }
    line
}

fn paint_curve(
    painter: &egui::Painter,
    line: &[Pos2],
    plot: Rect,
    zero_y: f32,
    enabled: f32,
    pulse: Option<f32>,
) {
    let mut mesh = Mesh::default();
    for (i, p) in line.iter().enumerate() {
        let color = curve_color(p.x, plot, enabled);
        let reach = ((p.y - zero_y).abs() / (plot.height() * 0.5)).clamp(0.0, 1.0);
        for (pos, a) in [(*p, 0.12 + 0.34 * reach), (Pos2::new(p.x, zero_y), 0.02)] {
            mesh.vertices.push(Vertex {
                pos,
                uv: egui::epaint::WHITE_UV,
                color: theme::alpha(color, a * enabled),
            });
        }
        if i > 0 {
            let b = (i as u32 - 1) * 2;
            mesh.indices
                .extend_from_slice(&[b, b + 1, b + 2, b + 1, b + 3, b + 2]);
        }
    }
    painter.add(Shape::mesh(mesh));

    // A spark runs along the curve each time the headset confirms new settings.
    let spark_x = pulse.map(|t| plot.left() + plot.width() * (t * 1.2 - 0.1));
    let stroke = |width: f32, a: f32| {
        PathStroke::new_uv(width, move |_, p| {
            let base = curve_color(p.x, plot, enabled);
            let lit = spark_x.map_or(0.0, |x| (1.0 - (p.x - x).abs() / 70.0).clamp(0.0, 1.0));
            theme::alpha(mix(base, Color32::WHITE, lit), a + (1.0 - a) * lit * 0.5)
        })
    };
    painter.add(Shape::line(line.to_vec(), stroke(9.0, 0.14)));
    painter.add(Shape::line(line.to_vec(), stroke(3.0, 1.0)));
}

fn catmull_rom(points: &[Pos2], steps: usize, bounds: Rect) -> Vec<Pos2> {
    let Some(&last) = points.last() else {
        return Vec::new();
    };
    let at = |i: isize| points[i.clamp(0, points.len() as isize - 1) as usize];
    let mut out = Vec::with_capacity(points.len() * steps + 1);
    for i in 0..points.len() as isize - 1 {
        let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        for s in 0..steps {
            let t = s as f32 / steps as f32;
            let (t2, t3) = (t * t, t * t * t);
            let y = 0.5
                * (2.0 * p1.y
                    + (p2.y - p0.y) * t
                    + (2.0 * p0.y - 5.0 * p1.y + 4.0 * p2.y - p3.y) * t2
                    + (3.0 * p1.y - p0.y - 3.0 * p2.y + p3.y) * t3);
            let x = p1.x + (p2.x - p1.x) * t;
            out.push(Pos2::new(x, y.clamp(bounds.top(), bounds.bottom())));
        }
    }
    out.push(last);
    out
}

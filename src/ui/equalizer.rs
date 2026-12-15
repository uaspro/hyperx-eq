//! Equalizer page: preset list on the left, one directly editable frequency curve on the right.

use super::preset_files::PresetFileOutcome;
use super::theme::{self, icon, mix};
use super::widgets::{self, Kind};
use super::{HistoryStep, StudioApp, WorkerCommand};
use crate::config::{BUILTIN_PRESETS, SavedPreset, headroom_shift_db};
use crate::ipc::SlotSyncStatus;
use crate::preset_io::unique_preset_name;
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
/// Slot settings: name and color, the apps that switch to the slot, the backup.
const SLOT_DRAWER_H: f32 = 112.0;
const ROW_H: f32 = 56.0;
const GRID: Color32 = Color32::from_rgb(31, 31, 40);
/// Wheel travel in points that counts as one step, so touchpads do not race through values.
const WHEEL_STEP: f32 = 30.0;

/// What Prevent clipping means for the active curve right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Headroom {
    /// No band above 0 dB is playing or about to be written.
    Clear,
    /// The curve written to the slot is lowered by this many dB.
    Lowered(f32),
    /// A band above 0 dB is playing. `apply_now`: Prevent clipping is on, but the slot still
    /// holds a curve from before (adopted from the headset or restored from the backup).
    MayClip { apply_now: bool },
}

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
        self.draw_presets_heading(ui);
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

    /// "Presets", with Import and Export on the right. Both open a file dialog; only one at a time.
    fn draw_presets_heading(&mut self, ui: &mut Ui) {
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 28.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let idle = !self.preset_dialog_open;
                let chip = |ui: &mut Ui, text: &str, aria: &str, tip: &str| {
                    let clicked = ui.scope(|ui| widgets::chip(ui, text, aria, idle, false));
                    clicked.response.on_hover_text(tip);
                    clicked.inner
                };
                if chip(
                    ui,
                    "Export",
                    "Export preset",
                    "Save the curve on the right to a .hxeq.json file you can share",
                ) {
                    self.preset_dialog_open = true;
                    self.send(WorkerCommand::ExportPresetFile {
                        name: self.state.config.preset_name.clone(),
                        gains_db: self.state.config.gains_db,
                    });
                }
                if chip(
                    ui,
                    "Import",
                    "Import preset",
                    "Add a preset from a .hxeq.json file or an AutoEQ GraphicEQ file",
                ) {
                    self.preset_dialog_open = true;
                    self.send(WorkerCommand::ImportPresetFile);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    widgets::heading(ui, "Presets");
                });
            },
        );
    }

    /// An import or export dialog closed.
    pub(super) fn preset_file_closed(&mut self, outcome: PresetFileOutcome) {
        self.preset_dialog_open = false;
        match outcome {
            PresetFileOutcome::Cancelled => {}
            PresetFileOutcome::Imported(preset) => self.imported_preset = Some(preset),
            PresetFileOutcome::Exported(file) => self.toast(format!("Exported {file}")),
            PresetFileOutcome::Failed(message) => self.push_toast(message, true, false),
        }
    }

    /// Save a preset read from a file next to the user's own and play it in the active slot, as
    /// one undoable edit. Runs inside the frame, so the usual sync and undo pick it up.
    pub(super) fn add_imported_preset(&mut self) {
        let Some(preset) = self.imported_preset.take() else {
            return;
        };
        let name = unique_preset_name(&self.state.config, &preset.name);
        let editable = self.can_edit_active_slot();
        let cfg = &mut self.state.config;
        cfg.custom_presets.push(SavedPreset {
            name: name.clone(),
            gains_db: preset.gains_db,
        });
        if editable {
            let active_slot = cfg.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
            cfg.set_slot_curve(active_slot, &name, preset.gains_db);
            cfg.enabled = true;
        }
        self.toast_undo(format!("Imported {name}"));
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
                Vec2::new(full.width(), SLOT_DRAWER_H),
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
        widgets::area(ui, graph, |ui| self.draw_curve(ui, graph));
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

            // Top row: "Slot N" and a badge only when there is something to know.
            let badge = match status {
                SlotSyncStatus::Pending => Some(("Saving", widgets::Tone::Warn)),
                SlotSyncStatus::Bypassed => Some(("EQ off", widgets::Tone::Warn)),
                SlotSyncStatus::Invalid => Some(("Can't read", widgets::Tone::Bad)),
                SlotSyncStatus::Unsupported => Some(("Unavailable", widgets::Tone::Neutral)),
                SlotSyncStatus::Synced if is_confirmed_active => {
                    Some(("Active", widgets::Tone::Good))
                }
                SlotSyncStatus::Synced | SlotSyncStatus::Unknown => None,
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

            if let Some((badge_text, tone)) = badge {
                let (badge_fg, badge_bg) = tone.colors();
                let badge_galley =
                    p.layout_no_wrap(badge_text.to_owned(), theme::strong(10.5), badge_fg);
                let badge_size = badge_galley.size() + Vec2::new(12.0, 4.0);
                let badge_rect = Rect::from_min_size(
                    Pos2::new(inner_right - badge_size.x, rect.top() + 6.0),
                    badge_size,
                );
                p.rect_filled(badge_rect, CornerRadius::same(8), badge_bg);
                p.galley(
                    badge_rect.center() - badge_galley.size() * 0.5,
                    badge_galley,
                    badge_fg,
                );
            }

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
                    format!("{slot_name}: saving your changes to the headset")
                }
                SlotSyncStatus::Bypassed => {
                    format!("{slot_name}: EQ is off. The saved curve is kept.")
                }
                SlotSyncStatus::Unknown => {
                    format!("{slot_name}: not read from the headset yet")
                }
                SlotSyncStatus::Synced if is_confirmed_active => {
                    format!("{slot_name}: playing on the headset now")
                }
                SlotSyncStatus::Synced => format!("Switch the headset to {slot_name}"),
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
        let write_block = self
            .state
            .onboard_profiles
            .as_ref()
            .and_then(|p| p.write_block_reason.clone());

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let editing = self.editing_slot_settings;
            let tip = if editing {
                "Close the slot settings"
            } else {
                "Rename this slot, pick its light color and apps, or restore the original curves"
            };
            let label = if editing { "Done" } else { "Slot settings" };
            let clicked = ui.scope(|ui| widgets::chip(ui, label, label, true, editing));
            clicked.response.on_hover_text(tip);
            if clicked.inner {
                self.editing_slot_settings = !self.editing_slot_settings;
                if !self.editing_slot_settings {
                    self.confirm_restore_backup = false;
                }
            }

            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                if let Some(reason) = write_block {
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
                    let name_label = ui.label(
                        egui::RichText::new("Name")
                            .font(theme::strong(12.0))
                            .color(theme::TEXT_SOFT),
                    );
                    let edit = ui
                        .add(
                            egui::TextEdit::singleline(&mut slot_name)
                                .id_salt(("slot-name", active_slot))
                                .font(theme::body(12.5))
                                .char_limit(32)
                                .margin(egui::Margin::symmetric(8, 4))
                                .background_color(theme::RAISED)
                                .desired_width(136.0),
                        )
                        .labelled_by(name_label.id);
                    if edit.changed() {
                        self.state.config.set_slot_name(active_slot, &slot_name);
                    }

                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Light color")
                            .font(theme::strong(12.0))
                            .color(theme::TEXT_SOFT),
                    )
                    .on_hover_text("The station ring flashes this color when the slot is selected");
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
                    let custom = ui.color_edit_button_srgb(&mut color);
                    // egui leaves its color button unnamed for screen readers.
                    custom.widget_info(|| {
                        WidgetInfo::labeled(WidgetType::ColorButton, ui.is_enabled(), "Custom slot color")
                    });
                    if custom.on_hover_text("Pick any color").changed() {
                        self.state.config.set_slot_color(active_slot, color);
                    }
                });

                // Row 2: Apps that switch the headset to this slot (per-game slots).
                ui.horizontal(|ui| self.draw_slot_apps(ui, active_slot));

                // Row 3: Per-device backup status + deliberate two-step restore.
                ui.horizontal(|ui| {
                    let backup_text = match &backup_info {
                        Some(_) if self.confirm_restore_backup && live => {
                            "Replace all three slots with the original curves?".to_owned()
                        }
                        Some(_) => "Your original headset curves are backed up.".to_owned(),
                        None => "Your original curves are backed up before the first change.".to_owned(),
                    };
                    let max_w = (ui.available_width() - 180.0).max(80.0);
                    let galley =
                        widgets::elided(ui, &backup_text, theme::body(12.0), theme::TEXT_MUTED, max_w);
                    ui.label(galley);

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_restore = live && backup_info.is_some();
                        if self.confirm_restore_backup && can_restore {
                            if widgets::chip(ui, "Cancel", "Cancel backup restore", true, false) {
                                self.confirm_restore_backup = false;
                            }
                            if widgets::chip(ui, "Confirm restore", "Confirm restore", true, true) {
                                self.restore_onboard_backup();
                            }
                        } else {
                            let tip = if can_restore {
                                "Put the original curves back into all three slots"
                            } else {
                                "Available once the headset is connected and its curves are backed up"
                            };
                            let clicked = ui.scope(|ui| {
                                widgets::chip(ui, "Restore backup", "Restore backup", can_restore, false)
                            });
                            clicked.response.on_hover_text(tip);
                            if clicked.inner {
                                self.confirm_restore_backup = true;
                            }
                        }
                    });
                });
            });
    }

    /// The apps that switch the headset to `slot` while they are in front, "Add app" and the
    /// "Switch slots for apps" master switch.
    fn draw_slot_apps(&mut self, ui: &mut Ui, slot: u8) {
        ui.label(
            egui::RichText::new("Apps")
                .font(theme::strong(12.0))
                .color(theme::TEXT_SOFT),
        )
        .on_hover_text(
            "While one of these apps is in front, the headset plays this slot. \
             When the app closes, the slot from before comes back.",
        );
        let mut remove: Option<String> = None;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let on = self.state.config.auto_slots.enabled;
            if widgets::toggle(ui, on, "Switch slots for apps") {
                self.state.config.auto_slots.enabled = !on;
            }
            ui.label(
                egui::RichText::new("Switch slots for apps")
                    .font(theme::body(12.0))
                    .color(theme::TEXT_SOFT),
            );
            ui.add_space(4.0);
            self.add_app_button(ui, slot);
            ui.add_space(4.0);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let apps: Vec<String> = self
                    .state
                    .config
                    .auto_slots
                    .apps_for(slot)
                    .map(str::to_owned)
                    .collect();
                if apps.is_empty() {
                    ui.label(
                        egui::RichText::new("No apps yet")
                            .font(theme::body(12.0))
                            .color(theme::TEXT_MUTED),
                    );
                    return;
                }
                ScrollArea::horizontal()
                    .id_salt(("slot-apps", slot))
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for app in &apps {
                                if app_token(ui, app) {
                                    remove = Some(app.clone());
                                }
                            }
                        });
                    });
            });
        });
        if let Some(app) = remove {
            self.state.config.auto_slots.remove(&app);
        }
    }

    /// "Add app": lists the apps with a window open; picking one switches to `slot` for it.
    fn add_app_button(&mut self, ui: &mut Ui, slot: u8) {
        let popup = ui.make_persistent_id(("add-app", slot));
        let chip = ui.scope(|ui| widgets::chip(ui, "Add app", "Add app", true, false));
        let chip_resp = chip
            .response
            .on_hover_text("Pick an open app that should switch to this slot");
        if chip.inner {
            ui.memory_mut(|m| m.toggle_popup(popup));
            if ui.memory(|m| m.is_popup_open(popup)) {
                self.window_apps = None;
                self.send(WorkerCommand::ListWindowApps);
            }
        }
        let mut picked: Option<String> = None;
        egui::popup_below_widget(
            ui,
            popup,
            &chip_resp,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_min_width(180.0);
                // One line per app; the list widens for long names.
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                let muted = |text: &str| {
                    egui::RichText::new(text)
                        .font(theme::body(12.5))
                        .color(theme::TEXT_MUTED)
                };
                let Some(open) = &self.window_apps else {
                    ui.label(muted("Looking for open apps…"));
                    return;
                };
                let rules = &self.state.config.auto_slots;
                let apps: Vec<&String> =
                    open.iter().filter(|a| rules.slot_for(a) != Some(slot)).collect();
                if apps.is_empty() {
                    ui.label(muted("No other apps are open"));
                    return;
                }
                // The popup starts out as tall as "Looking for open apps…"; let the list grow it.
                ScrollArea::vertical()
                    .max_height(220.0)
                    .min_scrolled_height(220.0)
                    .show(ui, |ui| {
                        for app in apps {
                            if ui.selectable_label(false, app.as_str()).clicked() {
                                picked = Some(app.clone());
                            }
                        }
                    });
            },
        );
        if let Some(app) = picked {
            ui.memory_mut(|m| m.close_popup());
            self.state.config.auto_slots.add(&app, slot);
            let text = if self.state.config.auto_slots.enabled {
                format!("{app} switches to {}", self.state.config.slot_name(slot))
            } else {
                format!("{app} added. Turn on Switch slots for apps to use it.")
            };
            self.toast(text);
        }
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
            ui.add_enabled_ui(editable, |ui| {
                if widgets::button(ui, None, "Reset to flat", Kind::Quiet)
                    .on_hover_text("Set every band to 0 dB")
                    .clicked()
                    && self.state.config.gains_db != [0.0; 10]
                {
                    self.state.config.gains_db = [0.0; 10];
                    self.state.config.enabled = true;
                    self.curve.start_wave();
                }
            });
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                self.draw_headroom(ui);
                ui.add_space(6.0);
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

    /// The Prevent clipping switch and what it does to the active curve right now.
    fn draw_headroom(&mut self, ui: &mut Ui) {
        let on = self.state.config.prevent_clipping;
        if widgets::toggle(ui, on, "Prevent clipping") {
            self.state.config.prevent_clipping = !on;
        }
        ui.label(
            egui::RichText::new("Prevent clipping")
                .font(theme::strong(12.5))
                .color(if on { theme::TEXT_SOFT } else { theme::TEXT_MUTED }),
        )
        .on_hover_text(
            "Lowers the whole curve so its loudest band sits at 0 dB. The sound keeps its shape; \
             raise the volume to make up for it.",
        );
        match self.headroom() {
            Headroom::Clear => {}
            Headroom::Lowered(shift) => {
                let text = format!("\u{2212}{shift:.1} dB applied; raise the volume");
                let w = ui.available_width();
                ui.label(widgets::elided(ui, &text, theme::body(12.5), theme::TEXT_MUTED, w))
                    .on_hover_text(text);
            }
            Headroom::MayClip { apply_now } => {
                let (aria, tip) = if apply_now {
                    (
                        "May clip: lower this slot now",
                        "This slot still holds a curve above 0 dB. Click to lower it now.",
                    )
                } else {
                    (
                        "May clip: turn on Prevent clipping",
                        "Bands above 0 dB can distort loud sounds. Click to turn on Prevent clipping.",
                    )
                };
                if clip_badge(ui, aria, tip) {
                    if apply_now {
                        self.lower_active_slot_now();
                    } else {
                        self.state.config.prevent_clipping = true;
                    }
                }
            }
        }
    }

    pub(super) fn headroom(&self) -> Headroom {
        let cfg = &self.state.config;
        if !cfg.enabled {
            return Headroom::Clear;
        }
        let shift = headroom_shift_db(&cfg.gains_db);
        if !cfg.prevent_clipping {
            return if shift > 0.0 {
                Headroom::MayClip { apply_now: false }
            } else {
                Headroom::Clear
            };
        }
        if self.active_slot_plays_boost() {
            Headroom::MayClip { apply_now: true }
        } else if shift > 0.0 {
            Headroom::Lowered(shift)
        } else {
            Headroom::Clear
        }
    }

    /// The headset has settled on a curve above 0 dB in the active slot. While an edit or a write
    /// is on its way, the stored curve is what counts.
    fn active_slot_plays_boost(&self) -> bool {
        let slot = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let settled = self.connected()
            && !self.state.syncing
            && self.dirty_since.is_none()
            && !self.unsent
            && self.pending_applies == 0
            && self.profile_in_flight == 0
            && self.slot_status(slot) == SlotSyncStatus::Synced;
        settled
            && self
                .state
                .onboard_profiles
                .as_ref()
                .and_then(|p| p.slots[slot as usize - 1].hardware_gains_db)
                .is_some_and(|hw| headroom_shift_db(&hw) > 0.0)
    }

    /// Write the active slot again so it gets the lowered curve.
    fn lower_active_slot_now(&mut self) {
        if !self.connected() {
            return;
        }
        let slot = self.state.config.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        self.profile_in_flight += 1;
        self.confirm_since = Some(self.now);
        self.send(WorkerCommand::WriteSlot {
            slot,
            name: self.state.config.slot_name(slot),
            gains_db: self.state.config.gains_db,
            activate: false,
            force: false,
        });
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

/// An app the slot switches for; clicking it removes the app.
fn app_token(ui: &mut Ui, exe: &str) -> bool {
    let galley = widgets::elided(ui, exe, theme::strong(12.0), theme::TEXT, 150.0);
    let size = Vec2::new(galley.size().x + 34.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let aria = format!("Remove {exe}");
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), &aria));
    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(8), mix(theme::RAISED, theme::HOVER, hover));
    p.galley(
        Pos2::new(rect.left() + 10.0, rect.center().y - galley.size().y * 0.5),
        galley,
        theme::TEXT,
    );
    p.text(
        Pos2::new(rect.right() - 13.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon::CLOSE,
        theme::icons(9.0),
        mix(theme::TEXT_MUTED, theme::TEXT, hover),
    );
    widgets::focus_ring(ui, &resp, rect, 8);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("Stop switching to this slot for {exe}"))
        .clicked()
}

fn is_builtin(name: &str) -> bool {
    BUILTIN_PRESETS
        .iter()
        .any(|b| b.name.eq_ignore_ascii_case(name))
}

/// Amber "May clip" badge that is also its one-click fix. Returns true when clicked.
fn clip_badge(ui: &mut Ui, aria: &str, tip: &str) -> bool {
    let (fg, bg) = widgets::Tone::Warn.colors();
    let glyph = ui
        .painter()
        .layout_no_wrap(icon::WARNING.to_owned(), theme::icons(11.0), fg);
    let text = ui
        .painter()
        .layout_no_wrap("May clip".to_owned(), theme::strong(11.5), fg);
    let glyph_w = glyph.size().x;
    let size = Vec2::new(glyph_w + text.size().x + 22.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), aria));
    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(12),
        mix(bg, theme::alpha(theme::AMBER, 0.35), hover),
    );
    let x = rect.left() + 9.0;
    let glyph_y = rect.center().y - glyph.size().y * 0.5;
    ui.painter().galley(Pos2::new(x, glyph_y), glyph, fg);
    ui.painter().galley(
        Pos2::new(x + glyph_w + 4.0, rect.center().y - text.size().y * 0.5),
        text,
        fg,
    );
    widgets::focus_ring(ui, &resp, rect, 12);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
        .clicked()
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

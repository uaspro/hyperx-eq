//! Small animated widget kit shared by every Studio page.

use super::theme::{self, icon, mix};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Galley, Key, Pos2, Rect, Response, Sense, Shape,
    Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo, WidgetType, epaint::RectShape,
    text::LayoutJob,
};
use std::sync::Arc;

pub const CARD_PAD: f32 = 18.0;

/// Paint a card at `rect` and run `add` inside its padding.
pub fn card<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.painter()
        .rect_filled(rect, CornerRadius::same(16), theme::CARD);
    area(ui, rect.shrink(CARD_PAD), add)
}

/// Run `add` in a child ui that covers exactly `rect`.
pub fn area<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    add(&mut child)
}

/// Single-line text that ends in an ellipsis when it does not fit.
pub fn elided(ui: &Ui, text: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap.max_width = max_w.max(0.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.fonts(|f| f.layout_job(job))
}

pub fn heading(ui: &mut Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .font(theme::strong(16.0))
            .color(theme::TEXT),
    );
}

pub fn note(ui: &mut Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .font(theme::body(12.5))
            .color(theme::TEXT_MUTED),
    );
}

pub fn section(ui: &mut Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .font(theme::strong(12.5))
            .color(theme::TEXT_SOFT),
    );
}

/// Soft circular light used for glows.
pub fn glow(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    painter.add(
        RectShape::filled(
            Rect::from_center_size(center, Vec2::splat(radius * 2.0)),
            CornerRadius::same(radius.min(255.0) as u8),
            color,
        )
        .with_blur_width(radius),
    );
}

pub fn focus_ring(ui: &Ui, resp: &Response, rect: Rect, radius: u8) {
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same(radius.saturating_add(2)),
            Stroke::new(1.5_f32, theme::TEXT),
            StrokeKind::Outside,
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Quiet,
}

pub fn button(ui: &mut Ui, glyph: Option<&str>, label: &str, kind: Kind) -> Response {
    named_button(ui, glyph, label, label, kind)
}

/// Like [`button`], with a fuller name for assistive technology than the visible text.
pub fn named_button(
    ui: &mut Ui,
    glyph: Option<&str>,
    label: &str,
    aria: &str,
    kind: Kind,
) -> Response {
    let (fill, hover_fill, fg) = match kind {
        Kind::Primary => (theme::ACCENT_FILL, theme::ACCENT, Color32::WHITE),
        Kind::Quiet => (theme::RAISED, theme::HOVER, theme::TEXT),
    };
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::strong(13.0), fg);
    let glyph = glyph.map(|g| {
        ui.painter()
            .layout_no_wrap(g.to_owned(), theme::icons(13.0), fg)
    });
    let glyph_w = glyph.as_ref().map_or(0.0, |g| g.size().x + 8.0);
    let size = Vec2::new(text.size().x + glyph_w + 26.0, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), aria));

    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    let press = ui
        .ctx()
        .animate_bool_responsive(resp.id.with("press"), resp.is_pointer_button_down_on());
    let body = rect.shrink(press * 1.5);
    ui.painter()
        .rect_filled(body, CornerRadius::same(10), mix(fill, hover_fill, hover));
    let mut x = rect.center().x - (text.size().x + glyph_w) * 0.5;
    if let Some(g) = glyph {
        let y = rect.center().y - g.size().y * 0.5;
        ui.painter().galley(Pos2::new(x, y), g, fg);
        x += glyph_w;
    }
    let y = rect.center().y - text.size().y * 0.5;
    ui.painter().galley(Pos2::new(x, y), text, fg);
    focus_ring(ui, &resp, rect, 10);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Icon-only button; `label` names it for assistive technology and doubles as the tooltip.
pub fn icon_button(ui: &mut Ui, glyph: &str, label: &str, enabled: bool) -> Response {
    ui.add_enabled_ui(enabled, |ui| {
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::click());
        paint_icon_button(ui, rect, &resp, glyph, label);
        resp
    })
    .inner
    .on_hover_text(label)
}

/// 28 px icon button for rows; `active` fills it with the accent color.
pub fn small_icon_button(ui: &mut Ui, glyph: &str, label: &str, enabled: bool, active: bool) -> bool {
    ui.add_enabled_ui(enabled, |ui| {
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
        let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
        let (fill, fg) = if active {
            (mix(theme::ACCENT_FILL, theme::ACCENT, hover), Color32::WHITE)
        } else {
            (
                mix(theme::RAISED, theme::HOVER, hover),
                mix(theme::TEXT_SOFT, theme::TEXT, hover),
            )
        };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            theme::icons(12.0),
            fg,
        );
        focus_ring(ui, &resp, rect, 8);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(label)
            .clicked()
    })
    .inner
}

pub fn paint_icon_button(ui: &Ui, rect: Rect, resp: &Response, glyph: &str, label: &str) {
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(9),
        theme::alpha(theme::HOVER, hover),
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        theme::icons(14.0),
        mix(theme::TEXT_SOFT, theme::TEXT, hover),
    );
    focus_ring(ui, resp, rect, 9);
}

/// Animated switch. Returns true when the user flips it.
pub fn toggle(ui: &mut Ui, on: bool, label: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(44.0, 26.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), on, label));
    let t = ui.ctx().animate_bool_responsive(resp.id, on);
    let hover = ui
        .ctx()
        .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
    let off = mix(
        Color32::from_rgb(58, 58, 72),
        Color32::from_rgb(72, 72, 88),
        hover,
    );
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(13),
        mix(off, mix(theme::ACCENT_FILL, theme::ACCENT, hover), t),
    );
    // The thumb stretches while it travels, which makes the direction of change readable.
    let stretch = (t * std::f32::consts::PI).sin() * 5.0;
    let x = egui::lerp(rect.left() + 13.0..=rect.right() - 13.0, t);
    ui.painter().rect_filled(
        Rect::from_center_size(
            Pos2::new(x, rect.center().y),
            Vec2::new(20.0 + stretch, 20.0),
        ),
        CornerRadius::same(10),
        Color32::WHITE,
    );
    focus_ring(ui, &resp, rect, 13);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Segmented control with a highlight that glides to the selected item.
pub fn segmented(
    ui: &mut Ui,
    rect: Rect,
    id: &str,
    items: &[(&str, &str)],
    selected: usize,
) -> Option<usize> {
    ui.painter()
        .rect_filled(rect, CornerRadius::same(12), theme::CARD);
    let inner = rect.shrink(4.0);
    let w = inner.width() / items.len() as f32;
    let base = ui.id().with(id);
    let pos = ui
        .ctx()
        .animate_value_with_time(base, selected as f32, ui.style().animation_time);
    ui.painter().rect_filled(
        Rect::from_min_size(
            Pos2::new(inner.left() + pos * w, inner.top()),
            Vec2::new(w, inner.height()),
        ),
        CornerRadius::same(9),
        theme::HOVER,
    );
    // Drop the icons rather than crowd the labels when the control is narrow.
    let widest = items
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), theme::strong(13.0), theme::TEXT)
                .size()
                .x
        })
        .fold(0.0_f32, f32::max);
    let show_icons = w >= widest + 22.0 + 8.0;
    let mut picked = None;
    for (i, (glyph, label)) in items.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(inner.left() + i as f32 * w, inner.top()),
            Vec2::new(w, inner.height()),
        );
        let resp = ui.interact(r, base.with(i), Sense::click());
        resp.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::SelectableLabel,
                ui.is_enabled(),
                i == selected,
                label,
            )
        });
        let near = (1.0 - (pos - i as f32).abs()).clamp(0.0, 1.0);
        let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
        let fg = mix(theme::TEXT_MUTED, theme::TEXT, near.max(hover));
        let text = ui
            .painter()
            .layout_no_wrap((*label).to_owned(), theme::strong(13.0), fg);
        let y = r.center().y - text.size().y * 0.5;
        if show_icons && !glyph.is_empty() {
            let left = r.center().x - (text.size().x + 22.0) * 0.5;
            ui.painter().text(
                Pos2::new(left + 7.0, r.center().y),
                Align2::CENTER_CENTER,
                *glyph,
                theme::icons(14.0),
                mix(fg, theme::ACCENT, near),
            );
            ui.painter().galley(Pos2::new(left + 22.0, y), text, fg);
        } else {
            ui.painter()
                .galley(Pos2::new(r.center().x - text.size().x * 0.5, y), text, fg);
        }
        focus_ring(ui, &resp, r, 9);
        if resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
            && i != selected
        {
            picked = Some(i);
        }
    }
    picked
}

/// Horizontal 0..=100 slider that fills `width`. Supports drag, wheel and arrow keys.
pub fn percent_slider(ui: &mut Ui, value: &mut u8, label: &str, width: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click_and_drag());
    let left = rect.left() + 10.0;
    let right = rect.right() - 10.0;
    if let Some(p) = resp.interact_pointer_pos() {
        let t = ((p.x - left) / (right - left)).clamp(0.0, 1.0);
        *value = (t * 100.0).round() as u8;
    }
    if resp.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let step = ui.input(|i| {
            i.num_presses(Key::ArrowRight) as i32 - i.num_presses(Key::ArrowLeft) as i32
        });
        *value = (*value as i32 + step * 5).clamp(0, 100) as u8;
    }
    let shown = *value as f64;
    resp.widget_info(|| WidgetInfo::slider(ui.is_enabled(), shown, label));

    let hot = ui
        .ctx()
        .animate_bool_responsive(resp.id, resp.hovered() || resp.is_pointer_button_down_on());
    let t = if resp.is_pointer_button_down_on() {
        // Reset the animation target while dragging so the thumb never lags the pointer.
        ui.ctx()
            .animate_value_with_time(resp.id.with("v"), *value as f32, 0.0)
    } else {
        ui.ctx().animate_value_with_time(
            resp.id.with("v"),
            *value as f32,
            ui.style().animation_time,
        )
    } / 100.0;
    let x = egui::lerp(left..=right, t);
    let y = rect.center().y;
    let track = Rect::from_min_max(Pos2::new(left, y - 3.0), Pos2::new(right, y + 3.0));
    ui.painter()
        .rect_filled(track, CornerRadius::same(3), theme::RAISED);
    ui.painter().rect_filled(
        Rect::from_min_max(track.min, Pos2::new(x, track.bottom())),
        CornerRadius::same(3),
        theme::ACCENT,
    );
    ui.painter().circle_filled(
        Pos2::new(x, y),
        8.0 + hot * 6.0,
        theme::alpha(theme::ACCENT, 0.22 * hot),
    );
    ui.painter()
        .circle_filled(Pos2::new(x, y), 8.0 + hot, Color32::WHITE);
    focus_ring(ui, &resp, rect, 8);
    resp
}

const SWATCHES: [(&str, [u8; 3]); 8] = [
    ("Red", [255, 0, 0]),
    ("Amber", [255, 165, 0]),
    ("Green", [0, 255, 70]),
    ("Cyan", [0, 220, 255]),
    ("Blue", [0, 85, 255]),
    ("Violet", [165, 0, 255]),
    ("Pink", [255, 0, 140]),
    ("White", [255, 255, 255]),
];

/// Quick colors plus a custom picker. Writes straight into `color`.
pub fn color_choice(ui: &mut Ui, color: &mut [u8; 3]) {
    let cell = (ui.available_width() / SWATCHES.len() as f32).min(40.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (name, rgb) in SWATCHES {
            let fill = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
            let selected = *color == rgb;
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(cell), Sense::click());
            resp.widget_info(|| {
                WidgetInfo::selected(WidgetType::RadioButton, ui.is_enabled(), selected, name)
            });
            let sel = ui.ctx().animate_bool_responsive(resp.id, selected);
            let hover = ui
                .ctx()
                .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
            let r = cell * 0.31 + hover * 1.5;
            ui.painter().circle_filled(rect.center(), r, fill);
            ui.painter().circle_stroke(
                rect.center(),
                r + 3.0,
                Stroke::new(2.0_f32, theme::alpha(theme::TEXT, sel)),
            );
            focus_ring(ui, &resp, rect, 8);
            if resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(name)
                .clicked()
            {
                *color = rgb;
            }
        }
    });
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size = Vec2::new(44.0, 28.0);
        let custom = ui.color_edit_button_srgb(color);
        // egui leaves its color button unnamed for screen readers.
        custom.widget_info(|| {
            WidgetInfo::labeled(WidgetType::ColorButton, ui.is_enabled(), "Custom color")
        });
        custom.on_hover_text("Pick any color");
        note(
            ui,
            &format!("Custom  #{:02X}{:02X}{:02X}", color[0], color[1], color[2]),
        );
    });
}

/// Arc gauge. `t` is the filled fraction (0..=1) of a 270° sweep.
pub fn gauge(painter: &egui::Painter, center: Pos2, radius: f32, t: f32, color: Color32) {
    let arc = |from: f32, to: f32| -> Vec<Pos2> {
        let steps = ((to - from).abs() * 72.0).ceil().max(2.0) as usize;
        (0..=steps)
            .map(|i| {
                let f = from + (to - from) * i as f32 / steps as f32;
                let a = (135.0 + f * 270.0).to_radians();
                center + Vec2::angled(a) * radius
            })
            .collect()
    };
    let width = 7.0;
    let sweep = |to: f32, c: Color32| {
        let pts = arc(0.0, to);
        for end in [pts[0], *pts.last().unwrap_or(&pts[0])] {
            painter.circle_filled(end, width * 0.5, c);
        }
        painter.add(Shape::line(pts, Stroke::new(width, c)));
    };
    sweep(1.0, theme::RAISED);
    if t > 0.005 {
        sweep(t.min(1.0), color);
    }
}

pub fn tile_background(ui: &Ui, rect: Rect, selected: f32, hover: f32) {
    let base = mix(theme::WELL, theme::RAISED, hover);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(12),
        mix(base, Color32::from_rgb(54, 22, 32), selected),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.5_f32, theme::alpha(theme::ACCENT, selected)),
        StrokeKind::Inside,
    );
}

/// Battery outline with a level fill.
pub fn battery(painter: &egui::Painter, rect: Rect, percent: f32, color: Color32) {
    let shell = Rect::from_min_max(rect.min, Pos2::new(rect.right() - 3.0, rect.bottom()));
    painter.rect_stroke(
        shell,
        CornerRadius::same(4),
        Stroke::new(1.4_f32, theme::TEXT_MUTED),
        StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_center_size(
            Pos2::new(rect.right() - 1.0, rect.center().y),
            Vec2::new(2.0, 5.0),
        ),
        CornerRadius::same(1),
        theme::TEXT_MUTED,
    );
    let well = shell.shrink(3.0);
    let w = well.width() * (percent / 100.0).clamp(0.06, 1.0);
    painter.rect_filled(
        Rect::from_min_size(well.min, Vec2::new(w, well.height())),
        CornerRadius::same(2),
        color,
    );
}

pub fn status_icon(error: bool) -> &'static str {
    if error { icon::WARNING } else { icon::CHECK }
}

/// Meaning of a status pill; every page uses the same colors for the same meaning.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
    Neutral,
}

impl Tone {
    pub fn colors(self) -> (Color32, Color32) {
        match self {
            Tone::Good => (theme::GREEN, Color32::from_rgb(20, 42, 33)),
            Tone::Warn => (theme::AMBER, Color32::from_rgb(46, 36, 22)),
            Tone::Bad => (theme::ACCENT, Color32::from_rgb(54, 22, 32)),
            Tone::Neutral => (theme::TEXT_SOFT, theme::RAISED),
        }
    }
}

/// Small rounded status label.
pub fn pill(ui: &mut Ui, text: &str, tone: Tone) -> Response {
    let (fg, bg) = tone.colors();
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::strong(11.5), fg);
    let size = Vec2::new(galley.size().x + 16.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, text));
    ui.painter().rect_filled(rect, CornerRadius::same(11), bg);
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, fg);
    resp
}

/// Compact secondary button used inside cards and rows. `aria` names it for assistive technology.
pub fn chip(ui: &mut Ui, text: &str, aria: &str, enabled: bool, active: bool) -> bool {
    ui.add_enabled_ui(enabled, |ui| {
        let fg = if active { Color32::WHITE } else { theme::TEXT };
        let galley = ui
            .painter()
            .layout_no_wrap(text.to_owned(), theme::strong(12.0), fg);
        let size = Vec2::new(galley.size().x + 20.0, 28.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), aria));
        let hover = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
        let fill = if active {
            mix(theme::ACCENT_FILL, theme::ACCENT, hover)
        } else {
            mix(theme::RAISED, theme::HOVER, hover)
        };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, fg);
        focus_ring(ui, &resp, rect, 8);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    })
    .inner
}

/// A rounded inset that groups one live control inside a card.
pub fn well<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::WELL)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Rounded square with a tinted glyph, the visual anchor of a row.
pub fn icon_badge(painter: &egui::Painter, center: Pos2, glyph: &str, tint: Color32) {
    let r = Rect::from_center_size(center, Vec2::splat(28.0));
    painter.rect_filled(r, CornerRadius::same(8), theme::alpha(tint, 0.16));
    painter.text(center, Align2::CENTER_CENTER, glyph, theme::icons(14.0), tint);
}

/// Icon, label and a switch on the right; `tip` explains the row on hover.
/// `extra` draws small controls just left of the switch. Returns true when flipped.
pub fn icon_switch_row(
    ui: &mut Ui,
    glyph: &str,
    tint: Color32,
    label: &str,
    tip: &str,
    on: bool,
    extra: impl FnOnce(&mut Ui),
) -> bool {
    ui.allocate_ui(Vec2::new(ui.available_width(), 36.0), |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let flipped = toggle(ui, on, label);
            extra(ui);
            let enabled = ui.is_enabled();
            let w = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 36.0), Sense::hover());
            let tint = if enabled { tint } else { theme::TEXT_MUTED };
            icon_badge(ui.painter(), Pos2::new(rect.left() + 14.0, rect.center().y), glyph, tint);
            let galley = elided(
                ui,
                label,
                theme::strong(13.0),
                if enabled { theme::TEXT } else { theme::TEXT_MUTED },
                w - 40.0,
            );
            ui.painter().galley(
                Pos2::new(rect.left() + 38.0, rect.center().y - galley.size().y * 0.5),
                galley,
                theme::TEXT,
            );
            resp.on_hover_text(tip);
            flipped
        })
        .inner
    })
    .inner
}

/// Small corner mark on an action tile: what the action does to its icon.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    None,
    Up,
    Down,
    Knob,
    Toggle,
    Text(&'static str),
}

/// Draw `mark` as a small round badge centered at `at`, next to an action icon.
pub fn paint_mark(painter: &egui::Painter, at: Pos2, mark: Mark) {
    let (glyph, font) = match mark {
        Mark::None => return,
        Mark::Up => (icon::ADD, theme::icons(8.0)),
        Mark::Down => (icon::MINUS, theme::icons(8.0)),
        Mark::Knob => (icon::ROTATE, theme::icons(8.0)),
        Mark::Toggle => (icon::POWER, theme::icons(8.0)),
        Mark::Text(t) => (t, theme::strong(9.5)),
    };
    painter.circle_filled(at, 7.5, theme::HOVER);
    painter.text(at, Align2::CENTER_CENTER, glyph, font, theme::TEXT);
}

/// Square, tappable picture of one choice: icon with an optional mark, short name underneath.
#[allow(clippy::too_many_arguments)]
pub fn tile(
    ui: &mut Ui,
    size: Vec2,
    glyph: &str,
    mark: Mark,
    label: &str,
    aria: &str,
    tip: &str,
    selected: bool,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(WidgetType::RadioButton, ui.is_enabled(), selected, aria)
    });
    let sel = ui.ctx().animate_bool_responsive(resp.id, selected);
    let hover = ui
        .ctx()
        .animate_bool_responsive(resp.id.with("hover"), resp.hovered());
    let enabled = ui.is_enabled();
    tile_background(ui, rect, sel, hover);
    let fg = if !enabled {
        theme::TEXT_MUTED
    } else {
        mix(theme::TEXT_SOFT, theme::TEXT, sel.max(hover))
    };
    let icon_c = Pos2::new(rect.center().x, rect.top() + 22.0);
    if glyph.is_empty() {
        // Keyboard keys: the key name is the picture.
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::strong(13.0),
            fg,
        );
    } else {
        ui.painter().text(
            icon_c,
            Align2::CENTER_CENTER,
            glyph,
            theme::icons(20.0),
            mix(fg, theme::ACCENT, sel),
        );
        paint_mark(ui.painter(), icon_c + Vec2::new(11.0, -9.0), mark);
        let mut job = LayoutJob::simple(label.to_owned(), theme::body(11.5), fg, rect.width() - 8.0);
        job.halign = egui::Align::Center;
        job.wrap.max_rows = 2;
        let text = ui.fonts(|f| f.layout_job(job));
        let top = icon_c.y + 16.0;
        ui.painter().galley(Pos2::new(rect.center().x, top), text, fg);
    }
    focus_ring(ui, &resp, rect, 12);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
        .clicked()
}

/// Label, optional one-line explanation and a switch on the right. Returns true when flipped.
/// `extra` draws small controls (a pill or a preview button) just left of the switch.
pub fn switch_row(
    ui: &mut Ui,
    label: &str,
    detail: Option<&str>,
    on: bool,
    extra: impl FnOnce(&mut Ui),
) -> bool {
    let h = if detail.is_some() { 38.0 } else { 28.0 };
    ui.allocate_ui(Vec2::new(ui.available_width(), h), |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let flipped = toggle(ui, on, label);
            extra(ui);
            let w = ui.available_width();
            let enabled = ui.is_enabled();
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(if detail.is_some() { 2.0 } else { 6.0 });
                let title = elided(
                    ui,
                    label,
                    theme::strong(13.0),
                    if enabled { theme::TEXT } else { theme::TEXT_MUTED },
                    w,
                );
                ui.label(title);
                if let Some(detail) = detail {
                    let galley = elided(ui, detail, theme::body(11.5), theme::TEXT_MUTED, w);
                    let elided_text = galley.elided;
                    let resp = ui.label(galley);
                    if elided_text {
                        resp.on_hover_text(detail);
                    }
                }
            });
            flipped
        })
        .inner
    })
    .inner
}

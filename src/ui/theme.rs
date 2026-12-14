//! Visual language of the Studio window: palette, Windows system fonts, icon glyphs and egui style.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, Vec2,
};
use std::path::PathBuf;
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(11, 11, 15);
pub const CARD: Color32 = Color32::from_rgb(20, 20, 26);
pub const WELL: Color32 = Color32::from_rgb(14, 14, 19);
pub const RAISED: Color32 = Color32::from_rgb(33, 33, 42);
pub const HOVER: Color32 = Color32::from_rgb(45, 45, 57);
pub const LINE: Color32 = Color32::from_rgb(36, 36, 46);
pub const TEXT: Color32 = Color32::from_rgb(245, 245, 248);
pub const TEXT_SOFT: Color32 = Color32::from_rgb(190, 191, 204);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(144, 145, 160);
/// Brand red used for lines, glows and highlights.
pub const ACCENT: Color32 = Color32::from_rgb(255, 46, 77);
/// Darker red that keeps white text readable on filled controls.
pub const ACCENT_FILL: Color32 = Color32::from_rgb(224, 30, 60);
/// Warm treble end of the EQ curve gradient.
pub const EMBER: Color32 = Color32::from_rgb(255, 138, 84);
pub const GREEN: Color32 = Color32::from_rgb(61, 220, 151);
pub const AMBER: Color32 = Color32::from_rgb(255, 186, 82);

const SEMIBOLD: &str = "semibold";
const ICONS: &str = "icons";

/// Glyphs shared by Segoe Fluent Icons (Windows 11) and Segoe MDL2 Assets (Windows 10).
pub mod icon {
    pub const EQUALIZER: &str = "\u{E9E9}";
    pub const LIGHT: &str = "\u{E706}";
    pub const HEADSET: &str = "\u{E95B}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const REDO: &str = "\u{E7A6}";
    pub const DELETE: &str = "\u{E74D}";
    pub const RESTORE: &str = "\u{E72C}";
    pub const ADD: &str = "\u{E710}";
    pub const CHECK: &str = "\u{E73E}";
    pub const CLOSE: &str = "\u{E711}";
    pub const VOLUME: &str = "\u{E767}";
    pub const MUTED: &str = "\u{E74F}";
    pub const MIC: &str = "\u{E720}";
    pub const GAME: &str = "\u{E7FC}";
    pub const PLAY: &str = "\u{E768}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const INFO: &str = "\u{E946}";
    pub const IMPORT: &str = "\u{E896}";
    pub const COPY: &str = "\u{E8C8}";
    pub const BELL: &str = "\u{EA8F}";
    pub const VOICE: &str = "\u{E8BD}";
    pub const KEYBOARD: &str = "\u{E765}";
    pub const STOP: &str = "\u{E71A}";
    pub const ROTATE: &str = "\u{E7AD}";
    pub const BLUETOOTH: &str = "\u{E702}";
    pub const NEXT: &str = "\u{E893}";
    pub const PREVIOUS: &str = "\u{E892}";
    pub const CENTER: &str = "\u{E8E3}";
    pub const MOON: &str = "\u{E708}";
    pub const POWER: &str = "\u{E7E8}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const MINUS: &str = "\u{E738}";
    pub const BATTERY: &str = "\u{E859}";
    pub const BATTERY_LOW: &str = "\u{E850}";
    pub const BATTERY_CHARGED: &str = "\u{E83E}";
    pub const MIC_OFF: &str = "\u{EC54}";
    pub const WIRELESS: &str = "\u{E701}";
    pub const MUSIC: &str = "\u{E8D6}";
    pub const TOUCH: &str = "\u{E815}";
}

pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ICONS.into()))
}

pub fn alpha(c: Color32, a: f32) -> Color32 {
    c.gamma_multiply(a.clamp(0.0, 1.0))
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

pub fn apply(ctx: &egui::Context, reduced_motion: bool) {
    ctx.set_fonts(load_fonts());
    ctx.set_theme(egui::Theme::Dark);

    let mut style = (*ctx.style()).clone();
    style.animation_time = if reduced_motion { 0.0 } else { 0.18 };
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.interaction.tooltip_delay = 0.35;
    style.interaction.selectable_labels = false;
    style.text_styles.insert(egui::TextStyle::Body, body(13.5));
    style
        .text_styles
        .insert(egui::TextStyle::Button, body(13.5));

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = RAISED;
    v.window_stroke = Stroke::new(1.0_f32, HOVER);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(10);
    v.extreme_bg_color = WELL;
    v.override_text_color = None;
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SOFT);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    for (w, fill) in [
        (&mut v.widgets.inactive, RAISED),
        (&mut v.widgets.hovered, HOVER),
        (&mut v.widgets.active, HOVER),
        (&mut v.widgets.open, HOVER),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::NONE;
        w.fg_stroke = Stroke::new(1.0_f32, TEXT);
        w.corner_radius = CornerRadius::same(8);
        w.expansion = 0.0;
    }
    v.selection.bg_fill = alpha(ACCENT, 0.4);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    style.visuals = v;
    ctx.set_style(style);
}

/// Use the fonts Windows already ships so the window looks native without growing the binary.
/// Every family falls back to egui's bundled fonts when a file is missing.
fn load_fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let dir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts");
    let mut load = |name: &str, files: &[&str]| -> bool {
        let Some(bytes) = files.iter().find_map(|f| std::fs::read(dir.join(f)).ok()) else {
            return false;
        };
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
        true
    };
    let has_body = load("segoe", &["segoeui.ttf"]);
    let has_strong = load(SEMIBOLD, &["seguisb.ttf", "segoeuib.ttf"]);
    let has_icons = load(ICONS, &["SegoeIcons.ttf", "segmdl2.ttf"]);

    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let chain = |first: &str, present: bool| {
        let mut list = Vec::with_capacity(fallback.len() + 1);
        if present {
            list.push(first.to_owned());
        }
        list.extend(fallback.iter().cloned());
        list
    };
    let body_chain = chain("segoe", has_body);
    let strong_chain = chain(SEMIBOLD, has_strong);
    let icon_chain = chain(ICONS, has_icons);
    fonts.families.insert(FontFamily::Proportional, body_chain);
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD.into()), strong_chain);
    fonts
        .families
        .insert(FontFamily::Name(ICONS.into()), icon_chain);
    fonts
}

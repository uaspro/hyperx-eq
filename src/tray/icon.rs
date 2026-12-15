//! Drawing the tray icon (the app icon with a status dot and a battery bar) and the app icon the
//! window uses.

use super::TrayColor;
use crate::indicators::LOW_BATTERY_THRESHOLD;
use crate::log_warn;

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, GetDC, HBITMAP, ReleaseDC,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, HICON, ICONINFO,
};

impl TrayColor {
    fn badge_rgb(self) -> (u8, u8, u8) {
        match self {
            TrayColor::Green => (0x22, 0xC5, 0x5E), // emerald green
            TrayColor::Amber => (0xF5, 0x9E, 0x0B), // warm amber
            TrayColor::Gray => (0x94, 0xA3, 0xB8),  // slate gray
            TrayColor::Red => (0xEF, 0x44, 0x44),   // alert red
        }
    }
}

/// Battery bar along the bottom of the tray icon, in 10 % steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BatteryBar {
    /// Filled tenths; at least one while any charge is left.
    tenths: u8,
    low: bool,
    charging: bool,
}

impl BatteryBar {
    pub(super) fn of(percent: u8, charging: bool) -> Self {
        let percent = percent.min(100);
        Self {
            tenths: if percent == 0 { 0 } else { ((percent + 5) / 10).max(1) },
            low: !charging && percent < LOW_BATTERY_THRESHOLD,
            charging,
        }
    }
}

/// What the tray icon shows: the status dot and, while the headset is connected, its battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TrayIconKey {
    pub(super) color: TrayColor,
    pub(super) battery: Option<BatteryBar>,
}

/// Tray icons made so far; each one is made the first time it is shown.
#[derive(Default)]
pub(super) struct TrayIcons {
    made: Vec<(TrayIconKey, HICON)>,
}

impl TrayIcons {
    pub(super) fn get(&mut self, key: TrayIconKey) -> HICON {
        if let Some(&(_, icon)) = self.made.iter().find(|(k, _)| *k == key) {
            return icon;
        }
        let icon = make_tray_icon(key);
        if !icon.is_null() {
            self.made.push((key, icon));
        }
        icon
    }
}

impl Drop for TrayIcons {
    fn drop(&mut self) {
        for &(_, icon) in &self.made {
            unsafe { DestroyIcon(icon) };
        }
    }
}

pub(super) const TRAY_ICON_SIZE: usize = 32;

/// RGBA pixels, top row first, of the 32x32 tray icon for `key`: the HyperX EQ app icon (dark
/// squircle, silver headphones, crimson EQ bars) with a bright status dot and the battery bar.
pub(super) fn tray_icon_rgba(key: TrayIconKey) -> Vec<u8> {
    const W: usize = TRAY_ICON_SIZE;
    const SS: usize = 3;
    let (r, g, b) = key.color.badge_rgb();
    let badge_col = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let inv = 1.0 / (W * SS) as f32;
    let ss2 = (SS * SS) as f32;
    let mut rgba = vec![0u8; W * W * 4];

    for y in 0..W {
        for x in 0..W {
            let mut ar = 0.0f32;
            let mut ag = 0.0f32;
            let mut ab = 0.0f32;
            let mut aa = 0.0f32;

            for sy in 0..SS {
                let v = ((y * SS + sy) as f32 + 0.5) * inv;
                for sx in 0..SS {
                    let u = ((x * SS + sx) as f32 + 0.5) * inv;
                    let mut c = sample_tray_icon(u, v, Some(badge_col));
                    if let Some(bar) = key.battery {
                        c = sample_battery_bar(c, u, v, bar);
                    }
                    let (sr, sg, sb, sa) = c;
                    ar += sr * sa;
                    ag += sg * sa;
                    ab += sb * sa;
                    aa += sa;
                }
            }

            let out_a = (aa / ss2).clamp(0.0, 1.0);
            let (pr, pg, pb) = if out_a > 1e-5 {
                (
                    ((ar / ss2) / out_a).clamp(0.0, 1.0),
                    ((ag / ss2) / out_a).clamp(0.0, 1.0),
                    ((ab / ss2) / out_a).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0, 0.0)
            };

            let idx = (y * W + x) * 4;
            rgba[idx] = (pr * 255.0).round() as u8;
            rgba[idx + 1] = (pg * 255.0).round() as u8;
            rgba[idx + 2] = (pb * 255.0).round() as u8;
            rgba[idx + 3] = (out_a * 255.0).round() as u8;
        }
    }
    rgba
}

/// Blend the battery bar over `col`: a dark track along the bottom left, clear of the status
/// dot, filled from the left. Red when low, green while charging, silver otherwise. Its edges sit
/// on whole pixels of the 32 px icon so it stays readable when Windows shows it at 16 px.
fn sample_battery_bar(
    col: (f32, f32, f32, f32),
    u: f32,
    v: f32,
    bar: BatteryBar,
) -> (f32, f32, f32, f32) {
    const PX: f32 = 1.0 / TRAY_ICON_SIZE as f32;
    // Track and the well inside it, in icon pixels: (left, top, right, bottom).
    const TRACK: (f32, f32, f32, f32) = (2.0, 25.0, 18.0, 31.0);
    const WELL: (f32, f32, f32, f32) = (3.0, 26.0, 17.0, 30.0);
    // Even 10 % shows as two lit pixels.
    const MIN_FILL: f32 = 2.0;
    let aa = 0.25 * PX;
    let rect = |(l, t, r, b): (f32, f32, f32, f32), radius: f32| {
        let d = sdf_rounded_box(
            u,
            v,
            (l + r) * 0.5 * PX,
            (t + b) * 0.5 * PX,
            (r - l) * 0.5 * PX,
            (b - t) * 0.5 * PX,
            radius * PX,
        );
        1.0 - smoothstep(-aa, aa, d)
    };
    let track_a = rect(TRACK, 1.0);
    if track_a <= 0.0 {
        return col;
    }
    let mut col = blend_rgba(col, (0.07, 0.08, 0.10, track_a));
    let well_a = rect(WELL, 0.0);
    if well_a <= 0.0 {
        return col;
    }
    let width = WELL.2 - WELL.0;
    let fill_px = if bar.tenths == 0 {
        0.0
    } else {
        (width * f32::from(bar.tenths) / 10.0).max(MIN_FILL)
    };
    let filled = 1.0 - smoothstep(-aa, aa, u - (WELL.0 + fill_px) * PX);
    let fill = if bar.low {
        (0.94, 0.27, 0.27)
    } else if bar.charging {
        (0.13, 0.77, 0.37)
    } else {
        (0.93, 0.95, 0.98)
    };
    let empty = (0.25, 0.27, 0.32);
    let mix = |a: f32, b: f32| a + (b - a) * filled;
    col = blend_rgba(
        col,
        (
            mix(empty.0, fill.0),
            mix(empty.1, fill.1),
            mix(empty.2, fill.2),
            well_a,
        ),
    );
    col
}

/// Make the tray icon for `key`, or null when Windows refuses.
fn make_tray_icon(key: TrayIconKey) -> HICON {
    const W: usize = TRAY_ICON_SIZE;
    const H: usize = TRAY_ICON_SIZE;

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: W as i32,
            biHeight: -(H as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [unsafe { std::mem::zeroed() }],
    };

    let mut bits_ptr: *mut core::ffi::c_void = null_mut();
    let hdc = unsafe { GetDC(null_mut()) };
    let color_bmp: HBITMAP = unsafe {
        CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0)
    };
    if !hdc.is_null() {
        unsafe { ReleaseDC(null_mut(), hdc) };
    }

    if color_bmp.is_null() || bits_ptr.is_null() {
        log_warn!("CreateDIBSection failed (err={})", unsafe { GetLastError() });
        return null_mut();
    }

    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, W * H * 4) };
    let mut mask_bits = [0xFFu8; (W / 8) * H];
    // The DIB stores BGRA.
    let rgba = tray_icon_rgba(key);
    for (i, (dst, src)) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rgba.as_chunks::<4>().0)
        .enumerate()
    {
        *dst = [src[2], src[1], src[0], src[3]];
        if src[3] >= 128 {
            let (x, y) = (i % W, i / W);
            mask_bits[y * (W / 8) + (x / 8)] &= !(0x80 >> (x % 8));
        }
    }

    unsafe {
        let mask_bmp: HBITMAP = CreateBitmap(W as i32, H as i32, 1, 1, mask_bits.as_ptr() as *const _);
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info);
        if icon.is_null() {
            log_warn!("CreateIconIndirect failed (err={})", GetLastError());
        }
        DeleteObject(color_bmp as _);
        if !mask_bmp.is_null() {
            DeleteObject(mask_bmp as _);
        }
        icon
    }
}

/// Shared clean app icon sampler used by the egui viewport icon.
pub fn sample_app_icon_rgba(u: f32, v: f32) -> (f32, f32, f32, f32) {
    sample_tray_icon(u, v, None)
}

fn sdf_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let dx = (px - cx).abs() - hx + r;
    let dy = (py - cy).abs() - hy + r;
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
}

fn sdf_capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h) - r
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn blend_rgba(dst: (f32, f32, f32, f32), src: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let out_a = src.3 + dst.3 * (1.0 - src.3);
    if out_a <= 1e-6 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let k = dst.3 * (1.0 - src.3);
    (
        (src.0 * src.3 + dst.0 * k) / out_a,
        (src.1 * src.3 + dst.1 * k) / out_a,
        (src.2 * src.3 + dst.2 * k) / out_a,
        out_a,
    )
}

fn sample_tray_icon(u: f32, v: f32, badge: Option<(f32, f32, f32)>) -> (f32, f32, f32, f32) {
    let aa = 0.022;
    let mut col = (0.0, 0.0, 0.0, 0.0);

    let bg_d = sdf_rounded_box(u, v, 0.5, 0.5, 0.46, 0.46, 0.20);
    let bg_a = 1.0 - smoothstep(-aa, aa, bg_d);
    if bg_a > 0.0 {
        let rim = smoothstep(-0.045, -0.015, bg_d) * (1.0 - smoothstep(-0.008, 0.01, bg_d));
        col = blend_rgba(
            col,
            (
                (0.09 + 0.16 * rim).min(1.0),
                (0.095 + 0.17 * rim).min(1.0),
                (0.13 + 0.22 * rim).min(1.0),
                bg_a,
            ),
        );
    }

    let arch_cy = 0.53;
    let arch_r = 0.30;
    let d_arch = if v <= arch_cy + 0.04 {
        ((u - 0.5).hypot(v - arch_cy) - arch_r).abs() - 0.050
    } else {
        (u - (0.5 - arch_r))
            .hypot(v - arch_cy)
            .min((u - (0.5 + arch_r)).hypot(v - arch_cy))
            - 0.050
    };
    let cup_l = sdf_rounded_box(u, v, 0.215, 0.61, 0.070, 0.145, 0.052);
    let cup_r = sdf_rounded_box(u, v, 0.785, 0.61, 0.070, 0.145, 0.052);
    let hp_a = 1.0 - smoothstep(-aa, aa, d_arch.min(cup_l).min(cup_r));
    if hp_a > 0.0 {
        col = blend_rgba(col, (0.93, 0.95, 0.98, hp_a));
    }

    let bars = [(0.38, 0.28), (0.50, 0.15), (0.62, 0.26)];
    let base_y = 0.74;
    for (bx, bh) in bars {
        let bd = sdf_capsule(u, v, bx, base_y - bh, bx, base_y, 0.036);
        let ba = 1.0 - smoothstep(-aa, aa, bd);
        if ba > 0.0 {
            col = blend_rgba(col, (0.96, 0.18, 0.28, ba));
        }
    }

    if let Some(badge) = badge {
        let dot_d = (u - 0.79).hypot(v - 0.79);
        let ring_a = 1.0 - smoothstep(-aa, aa, dot_d - 0.205);
        if ring_a > 0.0 {
            col = blend_rgba(col, (0.07, 0.08, 0.10, ring_a));
        }
        let dot_a = 1.0 - smoothstep(-aa, aa, dot_d - 0.145);
        if dot_a > 0.0 {
            col = blend_rgba(col, (badge.0, badge.1, badge.2, dot_a));
        }
    }

    col
}

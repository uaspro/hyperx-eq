//! Preset sharing: one preset as a small `*.hxeq.json` file, and AutoEQ `GraphicEQ:` text files
//! resampled to the ten onboard bands. Pure parsing and formatting plus thin file reads and
//! writes; the window shows the file dialogs.
//!
//! Imported curves are the user's shape, clamped to ±8 dB. They are never lowered here: with
//! Prevent clipping on, `Config::gains_to_write` lowers a curve when it is written to a slot.

use crate::config::Config;
use crate::protocol::{MAX_GAIN_DB, MIN_GAIN_DB, ONBOARD_EQ_FREQUENCIES};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::Path;

/// Extension of an exported preset file.
pub const PRESET_EXTENSION: &str = ".hxeq.json";
/// `format` value that marks a HyperX EQ preset file.
const FORMAT: &str = "hyperx-eq-preset";
/// The preset file version this app writes and reads.
const VERSION: u32 = 1;
/// A preset file is a few hundred bytes and an AutoEQ GraphicEQ file a few kilobytes; anything
/// larger is not one of them.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// Longest preset name, the same limit as "Save as new preset".
pub const MAX_NAME_CHARS: usize = 40;
/// Name for an imported preset whose file gives none.
const FALLBACK_NAME: &str = "Imported preset";

const NOT_A_PRESET: &str = "This file is not a HyperX EQ preset or an AutoEQ GraphicEQ file";
const BAD_POINT: &str = "The GraphicEQ line has a point that is not a frequency and a gain";

/// A preset read from a file, not saved yet.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedPreset {
    /// The name the file gives; [`unique_preset_name`] makes it fit next to the saved presets.
    pub name: String,
    /// The curve as drawn, within ±8 dB.
    pub gains_db: [f32; 10],
}

/// What a `*.hxeq.json` file holds.
#[derive(Serialize, Deserialize)]
struct PresetFile {
    format: String,
    version: u32,
    #[serde(default)]
    name: String,
    /// Written for people reading the file; the ten bands are fixed.
    #[serde(default)]
    bands_hz: Vec<u32>,
    gains_db: Vec<f32>,
}

/// The `*.hxeq.json` text for one preset.
pub fn preset_json(name: &str, gains_db: &[f32; 10]) -> Result<String, String> {
    let file = PresetFile {
        format: FORMAT.to_owned(),
        version: VERSION,
        name: clean_name(name),
        bands_hz: ONBOARD_EQ_FREQUENCIES.map(u32::from).to_vec(),
        gains_db: gains_db.to_vec(),
    };
    serde_json::to_string_pretty(&file)
        .map(|text| text + "\n")
        .map_err(|e| format!("Could not write the preset: {e}"))
}

/// Read a preset from the bytes of a `*.hxeq.json` file or an AutoEQ GraphicEQ text file.
/// `file_name` names the preset when the file does not.
pub fn parse_preset(bytes: &[u8], file_name: &str) -> Result<ImportedPreset, String> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err("This file is too large to be a preset".to_owned());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| NOT_A_PRESET.to_owned())?;
    let text = text.trim_start_matches('\u{feff}');
    if text.trim_start().starts_with('{') {
        parse_preset_json(text, file_name)
    } else {
        parse_graphic_eq(text, file_name)
    }
}

fn parse_preset_json(text: &str, file_name: &str) -> Result<ImportedPreset, String> {
    let file: PresetFile =
        serde_json::from_str(text).map_err(|_| "This preset file is damaged".to_owned())?;
    if file.format != FORMAT {
        return Err("This JSON file is not a HyperX EQ preset".to_owned());
    }
    if file.version > VERSION {
        return Err("This preset needs a newer version of HyperX EQ".to_owned());
    }
    let gains: [f32; 10] = file.gains_db.as_slice().try_into().map_err(|_| {
        format!("This preset has {} bands; HyperX EQ uses 10", file.gains_db.len())
    })?;
    if gains.iter().any(|g| !g.is_finite()) {
        return Err("This preset has a band that is not a number".to_owned());
    }
    let name = clean_name(&file.name);
    Ok(ImportedPreset {
        name: if name.is_empty() {
            name_from_file(file_name)
        } else {
            name
        },
        gains_db: gains.map(|g| g.clamp(MIN_GAIN_DB, MAX_GAIN_DB)),
    })
}

/// AutoEQ's `GraphicEQ: f1 g1; f2 g2; ...` line, read at the ten band centres. Between two points
/// the gain changes linearly with the logarithm of the frequency; outside them it stays level.
fn parse_graphic_eq(text: &str, file_name: &str) -> Result<ImportedPreset, String> {
    let line = text
        .lines()
        .map(str::trim)
        .find_map(|l| {
            l.get(..10)
                .filter(|head| head.eq_ignore_ascii_case("GraphicEQ:"))
                .map(|_| &l[10..])
        })
        .ok_or_else(|| NOT_A_PRESET.to_owned())?;
    let mut points: Vec<(f64, f64)> = Vec::new();
    for entry in line.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let mut parts = entry.split_whitespace();
        let point = match (parts.next(), parts.next(), parts.next()) {
            (Some(f), Some(g), None) => f.parse::<f64>().ok().zip(g.parse::<f64>().ok()),
            _ => None,
        };
        match point {
            Some((f, g)) if f.is_finite() && f > 0.0 && g.is_finite() => points.push((f, g)),
            _ => return Err(BAD_POINT.to_owned()),
        }
    }
    if points.is_empty() {
        return Err("The GraphicEQ line has no points".to_owned());
    }
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let gains = ONBOARD_EQ_FREQUENCIES.map(|f| {
        let g = gain_at(&points, f64::from(f)).clamp(MIN_GAIN_DB.into(), MAX_GAIN_DB.into());
        // On the headset's 0.1 dB grid; `+ 0.0` turns a rounded -0.0 into 0.0.
        ((g * 10.0).round() / 10.0 + 0.0) as f32
    });
    Ok(ImportedPreset {
        name: name_from_file(file_name),
        gains_db: gains,
    })
}

/// Gain at `freq` on the curve through `points` (sorted by frequency, at least one).
fn gain_at(points: &[(f64, f64)], freq: f64) -> f64 {
    match points.iter().position(|&(f, _)| f >= freq) {
        Some(0) => points[0].1,
        Some(i) => {
            let (f0, g0) = points[i - 1];
            let (f1, g1) = points[i];
            // f0 < freq <= f1, so the span is never zero.
            let t = (freq.ln() - f0.ln()) / (f1.ln() - f0.ln());
            g0 + (g1 - g0) * t
        }
        None => points[points.len() - 1].1,
    }
}

/// A preset name made from a file name: no folder or extension, and no " GraphicEQ" suffix
/// (AutoEQ names its files "<Headphone> GraphicEQ.txt").
pub fn name_from_file(file_name: &str) -> String {
    let base = file_name.rsplit(['\\', '/']).next().unwrap_or(file_name);
    let lower = base.to_ascii_lowercase();
    let stem = [PRESET_EXTENSION, ".json", ".txt"]
        .iter()
        .find(|ext| lower.ends_with(*ext))
        .map_or(base, |ext| &base[..base.len() - ext.len()])
        .trim();
    let lower = stem.to_ascii_lowercase();
    let stem = if lower.ends_with(" graphiceq") {
        &stem[..stem.len() - " graphiceq".len()]
    } else {
        stem
    };
    clean_name(stem)
}

/// One line of text: control characters become spaces, outer spaces go.
fn clean_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// `wanted`, cut to [`MAX_NAME_CHARS`], or with " 2", " 3"... added when a saved preset (the
/// user's or a built-in one) already has that name, so an import never replaces anything.
pub fn unique_preset_name(cfg: &Config, wanted: &str) -> String {
    let base = clean_name(wanted);
    let base = if base.is_empty() {
        FALLBACK_NAME.to_owned()
    } else {
        base
    };
    let free = |name: &str| cfg.saved_gains_for_preset(name).is_none();
    let first = cut(&base, MAX_NAME_CHARS);
    if free(&first) {
        return first;
    }
    (2u32..)
        .map(|n| {
            let suffix = format!(" {n}");
            format!("{}{suffix}", cut(&base, MAX_NAME_CHARS - suffix.len()))
        })
        .find(|name| free(name))
        .unwrap_or(first)
}

fn cut(text: &str, max_chars: usize) -> String {
    text.chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// File name offered when exporting `preset_name`: characters Windows does not allow in file
/// names become `_`.
pub fn export_file_name(preset_name: &str) -> String {
    let stem: String = preset_name
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows drops trailing dots and spaces from file names.
    let stem = stem.trim().trim_end_matches('.').trim_end();
    let stem = if stem.is_empty() { "HyperX EQ preset" } else { stem };
    format!("{stem}{PRESET_EXTENSION}")
}

/// Read a preset file picked by the user.
pub fn read_preset_file(path: &Path) -> Result<ImportedPreset, String> {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Could not read {file_name}: {e}"))?;
    parse_preset(&bytes, &file_name)
}

/// Save one preset to the file the user picked.
pub fn write_preset_file(path: &Path, name: &str, gains_db: &[f32; 10]) -> Result<(), String> {
    let text = preset_json(name, gains_db)?;
    fs::write(path, text).map_err(|e| {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("Could not save {file_name}: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SavedPreset, with_headroom};

    const LATE_NIGHT: [f32; 10] = [-4.0, -3.0, -1.0, 0.0, 1.0, 2.0, 2.0, 1.0, 0.0, -2.0];

    fn parse(text: &str) -> Result<ImportedPreset, String> {
        parse_preset(text.as_bytes(), "Some Headphone GraphicEQ.txt")
    }

    fn assert_close(actual: [f32; 10], expected: [f32; 10], within: f32) {
        for i in 0..10 {
            assert!(
                (actual[i] - expected[i]).abs() <= within,
                "{} Hz: {} vs {}\n{actual:?}",
                ONBOARD_EQ_FREQUENCIES[i],
                actual[i],
                expected[i]
            );
        }
    }

    #[test]
    fn an_exported_preset_imports_with_the_same_name_and_curve() {
        // Curves imported from NGENUITY keep extra decimals; they survive the trip unchanged.
        let gains = [7.04, 5.01, -2.46, 0.0, -8.0, 8.0, 0.1, -0.1, 3.3, 6.88];
        let text = preset_json("  Late night v2 ", &gains).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["format"], "hyperx-eq-preset");
        assert_eq!(value["version"], 1);
        assert_eq!(value["name"], "Late night v2");
        assert_eq!(
            value["bands_hz"],
            serde_json::json!([32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000])
        );
        let back = parse_preset(text.as_bytes(), "renamed.hxeq.json").unwrap();
        assert_eq!(
            back,
            ImportedPreset {
                name: "Late night v2".to_owned(),
                gains_db: gains,
            }
        );

        // Through a real file, as the dialogs do.
        let dir = std::env::temp_dir().join(format!("hyperx-eq-preset-io-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(export_file_name("Late night"));
        write_preset_file(&path, "Late night", &LATE_NIGHT).unwrap();
        let read = read_preset_file(&path).unwrap();
        assert_eq!(read.name, "Late night");
        assert_eq!(read.gains_db, LATE_NIGHT);

        // A file that lost its name is named after the file; a hand-edited band outside the
        // headset's range is clamped.
        let edited = text
            .replace("\"Late night v2\"", "\"\"")
            .replace("7.04", "12.5");
        let back = parse_preset(edited.as_bytes(), r"C:\Presets\Warm room.hxeq.json").unwrap();
        assert_eq!(back.name, "Warm room");
        assert_eq!(back.gains_db[0], 8.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_oversized_and_non_numeric_files_are_rejected_with_a_message() {
        let valid = preset_json("Late night", &LATE_NIGHT).unwrap();
        let cases: Vec<(String, &str)> = vec![
            (String::new(), "not a HyperX EQ preset or an AutoEQ GraphicEQ"),
            ("Preamp: -6 dB\nFilter 1: ON PK Fc 100 Hz Gain 3 dB Q 1".to_owned(), "not a HyperX EQ preset"),
            ("{\"format\": \"hyperx-eq-preset\", \"version\": 1,".to_owned(), "damaged"),
            ("{\"name\": \"Other app\", \"gains_db\": [1, 2]}".to_owned(), "damaged"),
            (valid.replace("hyperx-eq-preset", "other-eq"), "not a HyperX EQ preset"),
            (valid.replace("\"version\": 1", "\"version\": 2"), "needs a newer version"),
            (valid.replace(",\n    -2.0\n", "\n"), "has 9 bands; HyperX EQ uses 10"),
            (valid.replace("-4.0", "\"NaN\""), "damaged"),
            (valid.replace("-4.0", "NaN"), "damaged"),
            (valid.replace("-4.0", "1e40"), "not a number"),
            ("GraphicEQ: 20 1.0; 40 nan; 80 0".to_owned(), "not a frequency and a gain"),
            ("GraphicEQ: 20 1.0; 40 inf".to_owned(), "not a frequency and a gain"),
            ("GraphicEQ: -20 1.0; 40 2.0".to_owned(), "not a frequency and a gain"),
            ("GraphicEQ: 20 1.0; 40".to_owned(), "not a frequency and a gain"),
            ("GraphicEQ: 20 1.0 2.0".to_owned(), "not a frequency and a gain"),
            ("GraphicEQ: 20 dB; 40 2.0".to_owned(), "not a frequency and a gain"),
            ("GraphicEQ:   ;  ".to_owned(), "has no points"),
        ];
        for (text, message) in cases {
            let err = parse_preset(text.as_bytes(), "x.txt").unwrap_err();
            assert!(err.contains(message), "{text:?}: {err}");
        }

        // Not text at all.
        let err = parse_preset(&[0xFF, 0xFE, 0x00, 0x7B], "x.hxeq.json").unwrap_err();
        assert!(err.contains("not a HyperX EQ preset"), "{err}");

        // Too large, even when the start looks right; exactly the limit still reads.
        let mut big = valid.clone().into_bytes();
        big.resize(MAX_FILE_BYTES, b' ');
        assert!(parse_preset(&big, "big.hxeq.json").is_ok());
        big.push(b' ');
        let err = parse_preset(&big, "big.hxeq.json").unwrap_err();
        assert_eq!(err, "This file is too large to be a preset");

        // A large file on disk is read only up to the limit, then rejected.
        let dir = std::env::temp_dir().join(format!("hyperx-eq-preset-big-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huge.txt");
        fs::write(&path, vec![b'x'; MAX_FILE_BYTES * 3]).unwrap();
        assert_eq!(
            read_preset_file(&path).unwrap_err(),
            "This file is too large to be a preset"
        );
        let missing = read_preset_file(&dir.join("gone.hxeq.json")).unwrap_err();
        assert!(missing.starts_with("Could not read gone.hxeq.json"), "{missing}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn autoeq_graphiceq_is_resampled_on_a_log_axis_at_the_ten_bands() {
        // Points on and between the band centres; between two points the gain moves linearly
        // with log(frequency), so a band halfway (in octaves) between them gets the mean.
        let text = "\u{feff}# AutoEQ\r\ngraphicEQ: 16 4; 64 -2; 250 0; 1000 3; 4000 -3; 16000 1; 20000 5\r\n";
        let preset = parse(text).unwrap();
        assert_eq!(preset.name, "Some Headphone");
        // 125 Hz sits 0.491 of the way from 64 to 250 Hz in log terms: -2 + 2 * 0.491.
        assert_eq!(
            preset.gains_db,
            [1.0, -2.0, -1.0, 0.0, 1.5, 3.0, 0.0, -3.0, -1.0, 1.0]
        );

        // Points out of order and widely spaced; bands past either end stay level.
        let preset = parse("GraphicEQ: 12000 -1.5; 40 2.5; 100 2.5").unwrap();
        assert_eq!(
            preset.gains_db,
            [2.5, 2.5, 2.3, 1.7, 1.2, 0.6, 0.0, -0.6, -1.2, -1.5]
        );

        // A dense AutoEQ-style line (127 points from 20 Hz, about 1/12 octave apart) of a known
        // smooth curve lands within 0.1 dB of that curve at every band.
        let curve = |f: f64| 5.0 * (0.9 * (f / 20.0).log2()).sin() - 1.0;
        let line: Vec<String> = (0..127)
            .map(|i| {
                let f = (20.0 * 1.0563_f64.powi(i)).round();
                format!("{f} {:.2}", curve(f))
            })
            .collect();
        let preset = parse(&format!("GraphicEQ: {}", line.join("; "))).unwrap();
        let expected = ONBOARD_EQ_FREQUENCIES.map(|f| curve(f64::from(f)) as f32);
        assert_close(preset.gains_db, expected, 0.1);
        // Every band is on the headset's 0.1 dB grid.
        for g in preset.gains_db {
            assert_eq!((g * 10.0).round() / 10.0, g);
        }
    }

    #[test]
    fn autoeq_curves_are_clamped_to_8_db_and_lowered_only_when_written() {
        let preset =
            parse("GraphicEQ: 20 12; 50 12; 64 6; 1000 -3; 5000 -12.5; 20000 -20").unwrap();
        // +12 dB at 32 Hz and -18.8 dB at 16 kHz stop at the headset's limits.
        assert_eq!(preset.gains_db[0], 8.0);
        assert_eq!(preset.gains_db[1], 6.0);
        assert_eq!(preset.gains_db[9], -8.0);
        assert!(preset.gains_db.iter().all(|g| (MIN_GAIN_DB..=MAX_GAIN_DB).contains(g)));

        // The preset keeps the boost; with Prevent clipping on, the written curve peaks at 0 dB
        // and keeps the shape, and with it off it is written as imported.
        let mut cfg = Config::default();
        assert!(cfg.prevent_clipping);
        let written = cfg.gains_to_write(&preset.gains_db);
        assert_eq!(written, with_headroom(&preset.gains_db));
        assert_eq!(written[0], 0.0);
        assert_eq!(written[1], -2.0);
        assert_eq!(written.iter().copied().fold(f32::MIN, f32::max), 0.0);
        cfg.prevent_clipping = false;
        assert_eq!(cfg.gains_to_write(&preset.gains_db), preset.gains_db);
    }

    #[test]
    fn imported_names_are_unique_and_at_most_40_characters() {
        let mut cfg = Config::default();
        cfg.custom_presets.push(SavedPreset {
            name: "Late night".to_owned(),
            gains_db: LATE_NIGHT,
        });
        assert_eq!(unique_preset_name(&cfg, "  Movie night "), "Movie night");
        assert_eq!(unique_preset_name(&cfg, "late NIGHT"), "late NIGHT 2");
        cfg.custom_presets.push(SavedPreset {
            name: "Late night 2".to_owned(),
            gains_db: LATE_NIGHT,
        });
        assert_eq!(unique_preset_name(&cfg, "Late night"), "Late night 3");
        // Built-in names are taken too, so an import never becomes "your version" of one.
        assert_eq!(unique_preset_name(&cfg, "Balanced"), "Balanced 2");
        assert_eq!(unique_preset_name(&cfg, " \t\n"), "Imported preset");
        assert_eq!(unique_preset_name(&cfg, "Line one\nline two"), "Line one line two");

        let long = "Sennheiser HD 800 S (oratory1990 measurement) bass boost";
        let cut_once = unique_preset_name(&cfg, long);
        assert_eq!(cut_once.chars().count(), 40);
        assert!(long.starts_with(&cut_once));
        cfg.custom_presets.push(SavedPreset {
            name: cut_once.clone(),
            gains_db: LATE_NIGHT,
        });
        let second = unique_preset_name(&cfg, long);
        assert!(second.chars().count() <= 40, "{second}");
        assert!(second.ends_with(" 2") && long.starts_with(&second[..second.len() - 2]));
        // Multi-byte characters count as one each.
        let wide = "Ünïcödé ".repeat(8);
        assert_eq!(unique_preset_name(&cfg, &wide).chars().count(), 39);
    }

    #[test]
    fn file_names_and_preset_names_map_both_ways() {
        assert_eq!(export_file_name("Late night"), "Late night.hxeq.json");
        assert_eq!(export_file_name("A/B: \"v2\"?*"), "A_B_ _v2___.hxeq.json");
        assert_eq!(export_file_name("Ends with dots..."), "Ends with dots.hxeq.json");
        assert_eq!(export_file_name("  "), "HyperX EQ preset.hxeq.json");
        assert_eq!(name_from_file("Late night.hxeq.json"), "Late night");
        assert_eq!(name_from_file("Late night.HXEQ.JSON"), "Late night");
        assert_eq!(
            name_from_file(r"C:\AutoEq\results\Sennheiser HD 650 GraphicEQ.txt"),
            "Sennheiser HD 650"
        );
        assert_eq!(name_from_file("graphiceq.txt"), "graphiceq");
        assert_eq!(name_from_file("Ünïcödé GraphicEQ.TXT"), "Ünïcödé");
    }
}

//! Configuration storage (`%APPDATA%\hyperx-eq\config.toml`), built-in presets,
//! station lighting & prompt sound preferences, and HyperX NGENUITY preset importer.

use crate::protocol::{
    CHAT_MIX_CENTER, CHAT_MIX_STEP_MAX, CHAT_MIX_STEP_MIN, MAX_GAIN_DB, MIN_GAIN_DB,
    MicrophoneSettings, PromptSoundMode, STATION_BUTTON_COUNT, chat_mix_step_to_raw,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Default equalizer preset applied on first run when no `config.toml` exists yet.
/// Mapped to Cloud Alpha 2 Wireless onboard DSP bands:
/// 32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000 Hz.
pub const DEFAULT_PRESET_NAME: &str = "Flat";
pub const DEFAULT_PRESET_GAINS: [f32; 10] = [0.0; 10];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedPreset {
    pub name: String,
    pub gains_db: [f32; 10],
}

pub struct BuiltinPreset {
    pub name: &'static str,
    pub subtitle: &'static str,
    pub gains_db: [f32; 10],
}

pub const BUILTIN_PRESETS: &[BuiltinPreset] = &[
    BuiltinPreset {
        name: "Alpha 2 Clean V",
        subtitle: "Punchy V, 4 kHz dip fixed",
        gains_db: [7.5, 5.8, 2.8, 0.2, 0.4, 1.2, 2.8, 5.0, 5.2, 6.8],
    },
    BuiltinPreset {
        name: "Alpha 2 Bass Slam",
        subtitle: "Max impact bass and sparkle",
        gains_db: [8.0, 6.5, 3.5, 0.5, 0.5, 1.2, 2.6, 4.8, 5.4, 7.0],
    },
    BuiltinPreset {
        name: "Harman Reference",
        subtitle: "Balanced, studio-like",
        gains_db: [2.8, 2.2, 0.5, -1.2, -0.4, 0.2, 1.4, 2.2, 1.0, -0.5],
    },
    BuiltinPreset {
        name: "FPS Footsteps",
        subtitle: "Steps and reloads up front",
        gains_db: [-2.5, -2.0, -1.5, -0.5, 0.5, 1.5, 3.2, 4.5, 3.0, 1.0],
    },
    BuiltinPreset {
        name: "Warm Immersion",
        subtitle: "Deep bass, soft treble",
        gains_db: [4.5, 3.5, 1.8, 0.4, -0.5, -0.3, 0.6, 1.2, 1.5, 0.8],
    },
    BuiltinPreset {
        name: "Voice & Podcast",
        subtitle: "Clear speech, less rumble",
        gains_db: [-3.0, -2.0, -1.0, 0.8, 1.8, 2.4, 2.8, 1.5, -0.5, -1.5],
    },
    BuiltinPreset {
        name: DEFAULT_PRESET_NAME,
        subtitle: "No changes to the sound",
        gains_db: DEFAULT_PRESET_GAINS,
    },
];

/// Volume control circle lighting effect mode on the Cloud Alpha 2 Wireless base station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RingLightMode {
    #[default]
    Solid,
    Breathing,
    Wave,
    ColorCycle,
}

/// Complete lighting configuration for the HyperX Cloud Alpha 2 Wireless control station
/// (master power switch, brightness, volume control circle, and 6 individual buttons).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StationLightingConfig {
    /// Master kill switch. When `false`, ALL LEDs on the control station (volume circle + all 6 buttons)
    /// are completely disabled.
    #[serde(default = "default_true")]
    pub all_lights_enabled: bool,
    /// Global station LED brightness (0..=100%).
    #[serde(default = "default_brightness")]
    pub brightness: u8,
    /// Volume control circle power switch.
    #[serde(default = "default_true")]
    pub ring_enabled: bool,
    /// Volume control circle effect mode.
    #[serde(default)]
    pub ring_mode: RingLightMode,
    /// Volume control circle RGB color (used by Solid & Breathing modes).
    #[serde(default = "default_ring_color")]
    pub ring_color: [u8; 3],
    /// Master switch for the 6 individual station buttons.
    #[serde(default = "default_true")]
    pub buttons_enabled: bool,
    /// Per-button on/off state for buttons 1..=6.
    #[serde(default = "default_button_enabled")]
    pub button_enabled: [bool; STATION_BUTTON_COUNT],
    /// Per-button RGB colors for buttons 1..=6.
    #[serde(default = "default_button_colors")]
    pub button_colors: [[u8; 3]; STATION_BUTTON_COUNT],
    /// Still show the volume level on the volume control circle while every station light is
    /// off. With the lights on, volume changes are always shown.
    #[serde(default)]
    pub volume_display: bool,
}

/// Factory default colors for the 6 Cloud Alpha 2 Wireless base station buttons
/// (Mic Gain, Game/Chat, Sidetone, Mute, EQ, Play/Pause).
pub const FACTORY_RING_COLOR: [u8; 3] = [255, 0, 0];
pub const FACTORY_BUTTON_COLORS: [[u8; 3]; STATION_BUTTON_COUNT] = [
    [0xC5, 0x4B, 0x8C], // Button 1: Mic Gain (Magenta/Purple)
    [0x2D, 0x68, 0xC4], // Button 2: Game/Chat (Cobalt Blue)
    [0x18, 0xFF, 0xF0], // Button 3: Sidetone (Electric Cyan)
    [0xE7, 0x31, 0x21], // Button 4: Mute (HyperX Red)
    [0xFC, 0x99, 0x1D], // Button 5: EQ (Amber Gold)
    [0x96, 0xED, 0x45], // Button 6: Play/Pause (Emerald Green)
];

fn default_true() -> bool {
    true
}

fn default_brightness() -> u8 {
    50
}

fn default_ring_color() -> [u8; 3] {
    FACTORY_RING_COLOR
}

fn default_button_enabled() -> [bool; STATION_BUTTON_COUNT] {
    [true; STATION_BUTTON_COUNT]
}

fn default_button_colors() -> [[u8; 3]; STATION_BUTTON_COUNT] {
    FACTORY_BUTTON_COLORS
}

impl Default for StationLightingConfig {
    fn default() -> Self {
        Self {
            all_lights_enabled: true,
            brightness: default_brightness(),
            ring_enabled: true,
            ring_mode: RingLightMode::Solid,
            ring_color: default_ring_color(),
            buttons_enabled: true,
            button_enabled: default_button_enabled(),
            button_colors: default_button_colors(),
            volume_display: false,
        }
    }
}

impl StationLightingConfig {
    /// Restore factory defaults for the Volume Control Rotary Knob only.
    pub fn restore_knob_defaults(&mut self) {
        self.all_lights_enabled = true;
        if self.brightness == 0 {
            self.brightness = default_brightness();
        }
        self.ring_enabled = true;
        self.ring_mode = RingLightMode::Solid;
        self.ring_color = FACTORY_RING_COLOR;
    }

    /// Restore factory defaults for all 6 individual station buttons only.
    pub fn restore_button_defaults(&mut self) {
        self.all_lights_enabled = true;
        if self.brightness == 0 {
            self.brightness = default_brightness();
        }
        self.buttons_enabled = true;
        self.button_enabled = [true; STATION_BUTTON_COUNT];
        self.button_colors = FACTORY_BUTTON_COLORS;
    }

    /// Restore factory defaults for the entire control station (brightness, rotary knob, and all 6 buttons).
    pub fn restore_all_defaults(&mut self) {
        *self = Self::default();
    }

    /// Returns true if every light on the station is effectively off.
    pub fn is_fully_off(&self) -> bool {
        if !self.all_lights_enabled || self.brightness == 0 {
            return true;
        }
        let any_btn = self.buttons_enabled
            && (0..STATION_BUTTON_COUNT)
                .any(|i| self.button_enabled[i] && self.button_colors[i] != [0, 0, 0]);
        !self.ring_enabled && !any_btn
    }

    /// Whether volume changes (station wheel or headset buttons) should be shown on the volume
    /// control circle right now: always while the lights are on, and by choice while they are off.
    pub fn shows_volume(&self) -> bool {
        if self.all_lights_enabled {
            self.brightness > 0
        } else {
            self.volume_display
        }
    }

    /// Station brightness for the volume display, which can light up while the lights are off.
    pub fn volume_brightness(&self) -> u8 {
        if self.brightness == 0 {
            default_brightness()
        } else {
            self.brightness.min(100)
        }
    }

    /// Whether station button `i` is lit, taking the group switch into account.
    pub fn is_button_on(&self, i: usize) -> bool {
        self.buttons_enabled && self.button_enabled[i]
    }

    /// Light or darken one station button without changing how the others look.
    pub fn set_button_on(&mut self, i: usize, on: bool) {
        if !self.buttons_enabled {
            self.buttons_enabled = true;
            self.button_enabled = [false; STATION_BUTTON_COUNT];
        }
        self.button_enabled[i] = on;
    }

    /// Effective RGB values for the 6 individual buttons (`[0, 0, 0]` when off).
    pub fn effective_button_colors(&self) -> [[u8; 3]; STATION_BUTTON_COUNT] {
        if !self.all_lights_enabled || !self.buttons_enabled {
            return [[0, 0, 0]; STATION_BUTTON_COUNT];
        }
        let mut out = [[0u8; 3]; STATION_BUTTON_COUNT];
        for (i, slot) in out.iter_mut().enumerate() {
            if self.button_enabled[i] {
                *slot = self.button_colors[i];
            }
        }
        out
    }
}

/// Default Game focus step (`-3`, raw `125`) and Chat focus step (`+3`, raw `131`).
pub const DEFAULT_GAME_FOCUS_STEP: i8 = -3;
pub const DEFAULT_CHAT_FOCUS_STEP: i8 = 3;

/// User-chosen Game focus and Chat focus jump positions for the Headset balance mixer.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMixFocusConfig {
    /// Step toward Game (`-5..=-1`).
    #[serde(default = "default_game_focus_step")]
    pub game_focus: i8,
    /// Step toward Chat (`+1..=+5`).
    #[serde(default = "default_chat_focus_step")]
    pub chat_focus: i8,
}

fn default_game_focus_step() -> i8 {
    DEFAULT_GAME_FOCUS_STEP
}

fn default_chat_focus_step() -> i8 {
    DEFAULT_CHAT_FOCUS_STEP
}

impl Default for ChatMixFocusConfig {
    fn default() -> Self {
        Self {
            game_focus: default_game_focus_step(),
            chat_focus: default_chat_focus_step(),
        }
    }
}

impl ChatMixFocusConfig {
    pub fn sanitized(self) -> Self {
        Self {
            game_focus: self.game_focus.clamp(CHAT_MIX_STEP_MIN, -1),
            chat_focus: self.chat_focus.clamp(1, CHAT_MIX_STEP_MAX),
        }
    }

    pub fn game_focus_raw(self) -> u8 {
        let step = self.sanitized().game_focus;
        chat_mix_step_to_raw(step).unwrap_or(CHAT_MIX_CENTER - 3)
    }

    pub fn chat_focus_raw(self) -> u8 {
        let step = self.sanitized().chat_focus;
        chat_mix_step_to_raw(step).unwrap_or(CHAT_MIX_CENTER + 3)
    }
}

/// The three fixed quick settings start empty until the user saves live values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrophonePresets {
    pub gaming: Option<MicrophoneSettings>,
    pub meeting: Option<MicrophoneSettings>,
    pub late_night: Option<MicrophoneSettings>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    /// Master EQ switch. When false, flat 0.0 dB bypass is applied to hardware DSP while
    /// preserving `gains_db` so toggling back on restores your exact curve.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Human-readable name of the active equalizer preset.
    pub preset_name: String,
    /// Target onboard EQ slot on the HyperX Cloud Alpha 2 Wireless (1..=3).
    #[serde(default = "default_onboard_slot")]
    pub onboard_slot: u8,
    /// Whether to request hardware depop ramp when updating onboard EQ bands.
    #[serde(default = "default_with_depop")]
    pub with_depop: bool,
    /// 10-band gains in dB (clamped to ±8.0 dB, 0.1 dB hardware resolution) for:
    /// [32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000] Hz.
    pub gains_db: [f32; 10],
    /// User-saved custom presets.
    #[serde(default)]
    pub custom_presets: Vec<SavedPreset>,
    /// Headset notification sound mode (Tone / Beep vs Voice).
    #[serde(default)]
    pub prompt_mode: PromptSoundMode,
    /// Base station LED lighting configuration (volume control circle + 6 individual buttons).
    #[serde(default)]
    pub lighting: StationLightingConfig,
    /// Custom Game focus and Chat focus positions for the Game/Chat mixer.
    #[serde(default)]
    pub chat_mix: ChatMixFocusConfig,
    #[serde(default)]
    pub microphone_presets: MicrophonePresets,
}

fn default_enabled() -> bool {
    true
}

fn default_onboard_slot() -> u8 {
    1
}

fn default_with_depop() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            preset_name: DEFAULT_PRESET_NAME.to_string(),
            onboard_slot: default_onboard_slot(),
            with_depop: default_with_depop(),
            gains_db: DEFAULT_PRESET_GAINS,
            custom_presets: Vec::new(),
            prompt_mode: PromptSoundMode::Tone,
            lighting: StationLightingConfig::default(),
            chat_mix: ChatMixFocusConfig::default(),
            microphone_presets: MicrophonePresets::default(),
        }
    }
}

impl Config {
    /// Gains to program into the headset hardware DSP (all 0.0 dB when EQ is disabled).
    pub fn effective_gains(&self) -> [f32; 10] {
        if self.enabled {
            self.gains_db
        } else {
            [0.0; 10]
        }
    }

    /// Look up the saved gains for a preset name (checking custom overrides first, then built-ins).
    pub fn saved_gains_for_preset(&self, name: &str) -> Option<[f32; 10]> {
        if let Some(custom) = self
            .custom_presets
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
        {
            return Some(custom.gains_db);
        }
        BUILTIN_PRESETS
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| p.gains_db)
    }

    /// True when the active EQ gains differ from the stored version of `preset_name`
    /// by at least 0.05 dB on any band.
    pub fn is_current_preset_modified(&self) -> bool {
        match self.saved_gains_for_preset(&self.preset_name) {
            Some(saved) => (0..10).any(|i| (self.gains_db[i] - saved[i]).abs() >= 0.05),
            None => true,
        }
    }

    /// Save the current `gains_db` directly under the active `preset_name`.
    pub fn save_current_preset(&mut self) {
        let name = if self.preset_name.trim().is_empty() {
            "Custom EQ".to_string()
        } else {
            self.preset_name.trim().to_string()
        };
        self.preset_name = name.clone();
        if let Some(existing) = self
            .custom_presets
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&name))
        {
            existing.gains_db = self.gains_db;
        } else {
            self.custom_presets.push(SavedPreset {
                name,
                gains_db: self.gains_db,
            });
        }
    }

    pub fn config_dir() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("hyperx-eq")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    pub fn load_or_create() -> Result<Self, String> {
        let path = Self::config_path();
        if path.exists() {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
            let mut cfg: Config = toml::from_str(&text)
                .map_err(|e| format!("Failed to parse {}: {e}", path.display()))?;
            if !(1..=3).contains(&cfg.onboard_slot) {
                cfg.onboard_slot = 1;
            }
            for g in &mut cfg.gains_db {
                *g = g.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
            }
            cfg.lighting.brightness = cfg.lighting.brightness.min(100);
            cfg.chat_mix = cfg.chat_mix.sanitized();
            Ok(cfg)
        } else {
            let cfg = Config::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        let header = "# HyperX Cloud Alpha 2 Wireless — Onboard Hardware DSP Equalizer Config\n\
                      # Bands (Hz): [32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000]\n\
                      # Gain range: -8.0 .. +8.0 dB (0.1 dB hardware precision)\n\n";
        let body = toml::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        fs::write(&path, format!("{header}{body}"))
            .map_err(|e| format!("Failed to write {}: {e}", path.display()))
    }
}

/// Apply gentle [w, 1-2w, w] smoothing across adjacent EQ bands.
pub fn smooth_curve(gains: &[f32; 10], neighbor_weight: f32) -> [f32; 10] {
    let w = neighbor_weight.clamp(0.0, 0.35);
    let c = 1.0 - 2.0 * w;
    let mut out = [0.0f32; 10];
    for i in 0..10 {
        let prev = if i > 0 { gains[i - 1] } else { gains[i] };
        let next = if i + 1 < 10 { gains[i + 1] } else { gains[i] };
        let v = (w * prev + c * gains[i] + w * next).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
        out[i] = (v * 10.0).round() / 10.0;
    }
    out
}

/// Center a curve around 0 dB average to maximize dynamic headroom without altering tonal balance.
pub fn normalize_headroom(gains: &[f32; 10]) -> [f32; 10] {
    let min_v = gains.iter().copied().fold(f32::INFINITY, f32::min);
    let max_v = gains.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mid = (min_v + max_v) * 0.5;
    let mut out = [0.0f32; 10];
    for i in 0..10 {
        let v = (gains[i] - mid).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
        out[i] = (v * 10.0).round() / 10.0;
    }
    out
}

/// Default path to HyperX NGENUITY's Base64-encoded `preferences.json`.
pub fn ngenuity_preferences_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("NGENUITY").join("preferences.json")
}

/// Import a named 10-band equalizer preset from HyperX NGENUITY's Base64-encoded `preferences.json`.
pub fn import_preset_from_ngenuity(
    preferences_path: &Path,
    preset_name: &str,
) -> Result<[f32; 10], String> {
    let raw_b64 = fs::read_to_string(preferences_path)
        .map_err(|e| format!("Failed to read {}: {e}", preferences_path.display()))?;
    let json_bytes = decode_base64(raw_b64.trim())?;
    extract_preset_from_json(&json_bytes, preset_name)
}

pub fn extract_preset_from_json(json_bytes: &[u8], preset_name: &str) -> Result<[f32; 10], String> {
    let root: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("Invalid NGENUITY JSON: {e}"))?;

    let profiles = root
        .get("_profiles")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Missing `_profiles` in NGENUITY preferences".to_string())?;

    for profile in profiles {
        let storages = match profile.get("_deviceStorages").and_then(|v| v.as_array()) {
            Some(s) => s,
            None => continue,
        };
        for dev in storages {
            let all = match dev.get("AllStorages").and_then(|v| v.as_array()) {
                Some(a) => a,
                None => continue,
            };
            for item in all {
                let presets = match item.get("EqualizerPresets").and_then(|v| v.as_array()) {
                    Some(p) => p,
                    None => continue,
                };
                for preset in presets {
                    let name = preset.get("Name").and_then(|v| v.as_str()).unwrap_or("");
                    if name.eq_ignore_ascii_case(preset_name) {
                        let bands = preset
                            .get("BandsCollection")
                            .and_then(|v| v.as_array())
                            .and_then(|arr| arr.first())
                            .and_then(|v| v.as_array())
                            .ok_or_else(|| {
                                format!("Preset `{preset_name}` has no BandsCollection")
                            })?;
                        if bands.len() != 10 {
                            return Err(format!(
                                "Preset `{preset_name}` has {} bands (expected 10)",
                                bands.len()
                            ));
                        }
                        let mut gains = [0.0f32; 10];
                        for (i, b) in bands.iter().enumerate() {
                            gains[i] = b
                                .get("Gain")
                                .and_then(|v| v.as_f64())
                                .ok_or_else(|| format!("Band {i} missing Gain"))?
                                as f32;
                        }
                        return Ok(gains);
                    }
                }
            }
        }
    }

    Err(format!(
        "Preset `{preset_name}` not found in NGENUITY preferences"
    ))
}

/// Minimal RFC 4648 standard Base64 decoder (ignores ASCII whitespace).
fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = [0u8; 4];
    let mut count = 0usize;
    let mut pad = 0usize;

    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                pad += 1;
                0
            }
            other => return Err(format!("Invalid base64 byte: 0x{other:02X}")),
        };
        buf[count] = val;
        count += 1;
        if count == 4 {
            out.push((buf[0] << 2) | (buf[1] >> 4));
            if pad < 2 {
                out.push((buf[1] << 4) | (buf[2] >> 2));
            }
            if pad < 1 {
                out.push((buf[2] << 6) | buf[3]);
            }
            count = 0;
            pad = 0;
        }
    }
    if count != 0 {
        return Err("Truncated base64 input".to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_is_shown_while_lights_are_on_and_by_choice_while_they_are_off() {
        let old: StationLightingConfig = toml::from_str("all_lights_enabled = false").unwrap();
        assert!(!old.volume_display);
        assert!(!old.shows_volume());

        let mut lights = StationLightingConfig {
            ring_enabled: false,
            ..Default::default()
        };
        assert!(lights.shows_volume());
        lights.brightness = 0;
        assert!(!lights.shows_volume());

        lights.all_lights_enabled = false;
        assert!(!lights.shows_volume());
        lights.volume_display = true;
        assert!(lights.shows_volume());
        assert_eq!(lights.volume_brightness(), default_brightness());
        lights.brightness = 80;
        assert_eq!(lights.volume_brightness(), 80);
    }

    #[test]
    fn base64_and_ngenuity_json_extraction() {
        let sample = r#"{
            "_profiles": [{
                "_deviceStorages": [{
                    "AllStorages": [{
                        "EqualizerPresets": [{
                            "Name": "My Preset",
                            "BandsCollection": [[
                                {"Gain": 7.04}, {"Gain": 5.01}, {"Gain": 2.46},
                                {"Gain": 0.93}, {"Gain": 0.58}, {"Gain": 1.05},
                                {"Gain": 2.27}, {"Gain": 3.64}, {"Gain": 5.32},
                                {"Gain": 6.88}
                            ]]
                        }]
                    }]
                }]
            }]
        }"#;
        let gains = extract_preset_from_json(sample.as_bytes(), "My Preset").unwrap();
        assert!((gains[0] - 7.04).abs() < 1e-4);
        assert!((gains[9] - 6.88).abs() < 1e-4);

        let decoded = decode_base64("SGVsbG8sIFdvcmxkIQ==").unwrap();
        assert_eq!(decoded, b"Hello, World!");
    }

    #[test]
    fn config_roundtrips_toml_and_disable_bypass() {
        let mut cfg = Config::default();
        cfg.gains_db[0] = 4.0;
        assert!(cfg.enabled);
        assert_eq!(cfg.effective_gains()[0], 4.0);

        cfg.enabled = false;
        assert_eq!(cfg.effective_gains(), [0.0; 10]);

        let s = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&s).unwrap();
        assert!(!parsed.enabled);
        assert_eq!(parsed.preset_name, DEFAULT_PRESET_NAME);
        assert_eq!(parsed.onboard_slot, 1);
        assert_eq!(parsed.gains_db, cfg.gains_db);
    }

    #[test]
    fn preset_edit_detection_and_direct_save_and_lighting_defaults() {
        let mut cfg = Config::default();
        assert!(!cfg.is_current_preset_modified());

        cfg.gains_db[0] = 3.0;
        assert!(cfg.is_current_preset_modified());

        cfg.save_current_preset();
        assert!(!cfg.is_current_preset_modified());
        assert_eq!(cfg.custom_presets.len(), 1);
        assert_eq!(cfg.custom_presets[0].name, DEFAULT_PRESET_NAME);

        let mut lights = StationLightingConfig::default();
        assert!(!lights.is_fully_off());
        lights.all_lights_enabled = false;
        assert!(lights.is_fully_off());
        assert_eq!(lights.effective_button_colors(), [[0, 0, 0]; 6]);

        lights.ring_color = [1, 2, 3];
        lights.ring_mode = RingLightMode::Wave;
        lights.restore_knob_defaults();
        assert_eq!(lights.ring_color, FACTORY_RING_COLOR);
        assert_eq!(lights.ring_mode, RingLightMode::Solid);
        assert!(lights.ring_enabled);

        lights.button_colors = [[0, 0, 0]; 6];
        lights.button_enabled = [false; 6];
        lights.restore_button_defaults();
        assert_eq!(lights.button_colors, FACTORY_BUTTON_COLORS);
        assert_eq!(lights.button_enabled, [true; 6]);

        // Lighting one button while the group switch is off must not light the other five.
        lights.buttons_enabled = false;
        lights.set_button_on(2, true);
        let lit: Vec<bool> = (0..6).map(|i| lights.is_button_on(i)).collect();
        assert_eq!(lit, [false, false, true, false, false, false]);

        lights.brightness = 0;
        lights.restore_all_defaults();
        assert_eq!(lights, StationLightingConfig::default());

        let normed = normalize_headroom(&[7.0, 5.0, 3.0, 1.0, 1.0, 1.0, 3.0, 5.0, 6.0, 7.0]);
        let min_v = normed.iter().copied().fold(f32::INFINITY, f32::min);
        let max_v = normed.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!((min_v + max_v).abs() < 0.2);
    }

    #[test]
    fn chat_mix_focus_defaults_roundtrip_and_sanitizes_bounds() {
        // Older config files without [chat_mix] stay backward compatible.
        let legacy = r#"
            preset_name = "Flat"
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        "#;
        let parsed: Config = toml::from_str(legacy).unwrap();
        assert_eq!(parsed.chat_mix, ChatMixFocusConfig::default());
        assert_eq!(parsed.chat_mix.game_focus, -3);
        assert_eq!(parsed.chat_mix.chat_focus, 3);
        assert_eq!(parsed.chat_mix.game_focus_raw(), 125);
        assert_eq!(parsed.chat_mix.chat_focus_raw(), 131);

        let custom = ChatMixFocusConfig {
            game_focus: -5,
            chat_focus: 2,
        };
        let mut cfg = Config {
            chat_mix: custom,
            ..Config::default()
        };
        let serialized = toml::to_string_pretty(&cfg).unwrap();
        cfg = toml::from_str(&serialized).unwrap();
        assert_eq!(cfg.chat_mix, custom);
        assert_eq!(cfg.chat_mix.game_focus_raw(), 123);
        assert_eq!(cfg.chat_mix.chat_focus_raw(), 130);

        let bad = ChatMixFocusConfig {
            game_focus: 2,
            chat_focus: -1,
        }
        .sanitized();
        assert_eq!(bad.game_focus, -1);
        assert_eq!(bad.chat_focus, 1);

        let extreme = ChatMixFocusConfig {
            game_focus: -9,
            chat_focus: 9,
        }
        .sanitized();
        assert_eq!(extreme.game_focus, -5);
        assert_eq!(extreme.chat_focus, 5);
    }

    #[test]
    fn microphone_presets_migrate_empty_and_roundtrip_under_fixed_names_without_mute() {
        let legacy = r#"
            preset_name = "Late night"
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
            microphone_muted = false
        "#;
        let mut cfg: Config = toml::from_str(legacy).unwrap();
        assert_eq!(cfg.microphone_presets, MicrophonePresets::default());
        cfg.microphone_presets = MicrophonePresets {
            gaming: Some(MicrophoneSettings {
                gain: 12,
                monitoring: true,
                sidetone: 7,
            }),
            meeting: Some(MicrophoneSettings {
                gain: 6,
                monitoring: false,
                sidetone: 3,
            }),
            late_night: Some(MicrophoneSettings {
                gain: 4,
                monitoring: true,
                sidetone: 1,
            }),
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[microphone_presets.gaming]"));
        assert!(text.contains("[microphone_presets.meeting]"));
        assert!(text.contains("[microphone_presets.late_night]"));
        assert!(!text.contains("muted"));
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), cfg);
        let with_obsolete_mute = text.replace("gain = 4", "gain = 4\nmicrophone_muted = false");
        assert_eq!(toml::from_str::<Config>(&with_obsolete_mute).unwrap(), cfg);
        assert_eq!(
            cfg.preset_name, "Late night",
            "EQ names are independent of mic slots"
        );
    }
}

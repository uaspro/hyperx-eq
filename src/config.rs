//! Configuration storage (`%APPDATA%\hyperx-eq\config.toml`), built-in presets,
//! station lighting & prompt sound preferences, and HyperX NGENUITY preset importer.

use crate::protocol::{
    CHAT_MIX_STEP_MAX, CHAT_MIX_STEP_MIN, MAX_GAIN_DB, MIN_GAIN_DB, ONBOARD_EQ_SLOT_COUNT,
    PromptSoundMode, STATION_BUTTON_COUNT,
};
use crate::autoswitch::AutoSlotsConfig;
use crate::shortcuts::GlobalShortcutsConfig;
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
        subtitle: "Big bass, bright treble",
        gains_db: [7.5, 5.8, 2.8, 0.2, 0.4, 1.2, 2.8, 5.0, 5.2, 6.8],
    },
    BuiltinPreset {
        name: "Balanced",
        subtitle: "A little extra bass and clarity",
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

/// Built-in presets renamed since 1.1.0 (old name, new name); the curves are unchanged.
const RENAMED_BUILTIN_PRESETS: [(&str, &str); 1] = [("Harman Reference", "Balanced")];

/// Volume control circle lighting effect mode on the Cloud Alpha 2 Wireless base station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RingLightMode {
    #[default]
    Solid,
    Breathing,
    Wave,
    ColorCycle,
}

/// Effective base lighting mode for the control station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StationLightingMode {
    /// Normal decorative lighting (configured ring effect, 6 button colors, and brightness).
    Normal,
    /// Station stays completely dark at rest; enabled cues briefly wake the LEDs for 2 seconds.
    Stealth,
    /// Station stays dark; only legacy `volume_display` (if enabled) lights the ring.
    Off,
}

/// Status key setting meaning "pick the key from the station's key actions" (the default).
pub const AUTO_STATUS_KEY: u8 = 0;
/// The Mic mute and Sidetone keys 1.1.0 stored by default. Factory Key 4 is Playback mute, so a
/// stored 4 the user never picked counts as automatic (see [`StatusKeyChoice::LegacyDefault`]).
pub const LEGACY_MIC_MUTE_KEY: u8 = 4;
pub const LEGACY_SIDETONE_KEY: u8 = 3;

/// How the station key for the Mic is muted or Sidetone is on alert is picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKeyChoice {
    /// The key whose action matches the alert.
    Auto,
    /// This physical key (`1..=6`), picked by the user.
    Key(u8),
    /// 1.1.0's default key, never picked by the user: used while that key carries a matching
    /// action, automatic otherwise.
    LegacyDefault(u8),
}

fn status_key_choice(key: u8, chosen: bool, legacy: u8) -> StatusKeyChoice {
    match key.min(STATION_BUTTON_COUNT as u8) {
        AUTO_STATUS_KEY => StatusKeyChoice::Auto,
        k if k == legacy && !chosen => StatusKeyChoice::LegacyDefault(k),
        k => StatusKeyChoice::Key(k),
    }
}

/// Per-event Smart RGB indicator controls, kept strictly separate from permanent lighting colors
/// and effects. Fresh configs turn on Mic is muted, Battery is low and Headset disconnects; a key
/// missing from an older file reads as off, so an upgrade lights nothing new. `volume` defaults
/// to `true` in normal lights-on mode to preserve existing volume feedback on upgrade.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SmartIndicatorsConfig {
    /// Show volume changes on the ring while station lights are on.
    /// (Lights-off and Stealth use `StationLightingConfig::volume_display`.)
    #[serde(default = "default_true")]
    pub volume: bool,
    /// Indicate confirmed microphone input mute in red on the Mic mute key.
    #[serde(default)]
    pub mic_mute: bool,
    /// Indicate confirmed sidetone (monitoring) in purple on the Sidetone key.
    #[serde(default)]
    pub sidetone: bool,
    /// Hold Mic mute and Sidetone key indicators steady in normal lights-on mode instead of
    /// showing a brief 2-second cue. Always ignored in Stealth mode to avoid light leakage.
    #[serde(default = "default_true")]
    pub steady_in_normal: bool,
    /// Show opposing Game/Chat balance segments on the ring when mix changes.
    #[serde(default)]
    pub chat_mix: bool,
    /// Briefly flash the ring in the selected slot's color on a confirmed onboard profile change.
    #[serde(default)]
    pub profile_switch: bool,
    /// Unused: "Show battery on station" is an action that works without a switch. Still parsed
    /// and saved so config files keep loading and round-trip unchanged.
    #[serde(default)]
    pub battery_check: bool,
    /// Briefly pulse amber on the ring when charge drops below 15% while not charging.
    #[serde(default)]
    pub low_battery: bool,
    /// Show a short link-loss cue on the ring when wireless RF drops while USB stays connected.
    #[serde(default)]
    pub rf_disconnect: bool,
    /// Briefly show a green cue on the ring on a genuine charging transition to 100%.
    #[serde(default)]
    pub charging_complete: bool,
    /// 1-based station key (`1..=6`) for the Mic mute indicator, or `0` (the default) for the key
    /// whose action is Mic mute, else Mic gain (see `indicators::StatusKeys`).
    #[serde(default)]
    pub mic_mute_key: u8,
    /// 1-based station key (`1..=6`) for the Sidetone indicator, or `0` (the default) for the key
    /// whose action toggles sidetone, else changes it.
    #[serde(default)]
    pub sidetone_key: u8,
    /// The user picked `mic_mute_key` in this version. Files written by 1.1.0 lack it, so their
    /// stored 4 (that version's default) is read as [`StatusKeyChoice::LegacyDefault`].
    #[serde(default)]
    pub mic_mute_key_chosen: bool,
    /// The user picked `sidetone_key` in this version (see `mic_mute_key_chosen`).
    #[serde(default)]
    pub sidetone_key_chosen: bool,
}

impl Default for SmartIndicatorsConfig {
    fn default() -> Self {
        Self {
            volume: true,
            mic_mute: true,
            sidetone: false,
            steady_in_normal: true,
            chat_mix: false,
            profile_switch: false,
            battery_check: false,
            low_battery: true,
            rf_disconnect: true,
            charging_complete: false,
            mic_mute_key: AUTO_STATUS_KEY,
            sidetone_key: AUTO_STATUS_KEY,
            mic_mute_key_chosen: false,
            sidetone_key_chosen: false,
        }
    }
}

/// Alerts for a config saved before they existed: all off, so an upgrade lights nothing new.
fn upgrade_indicators() -> SmartIndicatorsConfig {
    SmartIndicatorsConfig {
        mic_mute: false,
        low_battery: false,
        rf_disconnect: false,
        ..SmartIndicatorsConfig::default()
    }
}

impl SmartIndicatorsConfig {
    pub fn sanitized(self) -> Self {
        Self {
            mic_mute_key: self.mic_mute_key.min(STATION_BUTTON_COUNT as u8),
            sidetone_key: self.sidetone_key.min(STATION_BUTTON_COUNT as u8),
            ..self
        }
    }

    pub fn mic_mute_key_choice(&self) -> StatusKeyChoice {
        status_key_choice(self.mic_mute_key, self.mic_mute_key_chosen, LEGACY_MIC_MUTE_KEY)
    }

    pub fn sidetone_key_choice(&self) -> StatusKeyChoice {
        status_key_choice(self.sidetone_key, self.sidetone_key_chosen, LEGACY_SIDETONE_KEY)
    }

    /// The user picks the Mic mute key: `1..=6`, or [`AUTO_STATUS_KEY`].
    pub fn choose_mic_mute_key(&mut self, key: u8) {
        self.mic_mute_key = key.min(STATION_BUTTON_COUNT as u8);
        self.mic_mute_key_chosen = true;
    }

    /// The user picks the Sidetone key: `1..=6`, or [`AUTO_STATUS_KEY`].
    pub fn choose_sidetone_key(&mut self, key: u8) {
        self.sidetone_key = key.min(STATION_BUTTON_COUNT as u8);
        self.sidetone_key_chosen = true;
    }
}

/// Complete lighting configuration for the HyperX Cloud Alpha 2 Wireless control station
/// (master power switch, Stealth mode, brightness, volume control circle, 6 buttons, and cues).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StationLightingConfig {
    /// Master kill switch. When `false`, decorative LEDs on the control station stay off.
    #[serde(default = "default_true")]
    pub all_lights_enabled: bool,
    /// Explicit Stealth mode: station stays dark between enabled Smart RGB cues and returns
    /// to complete darkness after 2 seconds with no persistent light leakage.
    #[serde(default)]
    pub stealth_mode: bool,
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
    /// Still show the volume level on the volume control circle while the station is dark
    /// (Off or Stealth). With the lights on, `indicators.volume` controls volume feedback.
    #[serde(default)]
    pub volume_display: bool,
    /// Independent Smart RGB indicator controls.
    #[serde(default = "upgrade_indicators")]
    pub indicators: SmartIndicatorsConfig,
    /// Set by the first switch into Stealth (see [`Self::enter_stealth_mode`]).
    #[serde(default)]
    pub stealth_alerts_suggested: bool,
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
            stealth_mode: false,
            brightness: default_brightness(),
            ring_enabled: true,
            ring_mode: RingLightMode::Solid,
            ring_color: default_ring_color(),
            buttons_enabled: true,
            button_enabled: default_button_enabled(),
            button_colors: default_button_colors(),
            volume_display: false,
            indicators: SmartIndicatorsConfig::default(),
            stealth_alerts_suggested: false,
        }
    }
}

/// Lighting for a config saved before the `[lighting]` section existed (alerts off).
fn upgrade_lighting() -> StationLightingConfig {
    StationLightingConfig {
        indicators: upgrade_indicators(),
        ..StationLightingConfig::default()
    }
}

impl StationLightingConfig {
    /// Effective base lighting mode (Normal, Stealth, or Off).
    pub fn mode(&self) -> StationLightingMode {
        if self.stealth_mode {
            StationLightingMode::Stealth
        } else if self.all_lights_enabled {
            StationLightingMode::Normal
        } else {
            StationLightingMode::Off
        }
    }

    pub fn set_normal_mode(&mut self) {
        self.all_lights_enabled = true;
        self.stealth_mode = false;
    }

    pub fn set_stealth_mode(&mut self) {
        self.all_lights_enabled = false;
        self.stealth_mode = true;
    }

    /// Switch into Stealth from On or Off. On the first switch ever, if no alert would light the
    /// dark station, turn on the recommended ones (Mic is muted, Battery is low, Headset
    /// disconnects, Volume changes) and return true, so the caller can say so.
    pub fn enter_stealth_mode(&mut self) -> bool {
        if self.mode() == StationLightingMode::Stealth {
            return false;
        }
        self.set_stealth_mode();
        if std::mem::replace(&mut self.stealth_alerts_suggested, true) {
            return false;
        }
        let ind = &self.indicators;
        let any_alert = self.volume_display
            || ind.mic_mute
            || ind.sidetone
            || ind.chat_mix
            || ind.profile_switch
            || ind.low_battery
            || ind.rf_disconnect
            || ind.charging_complete;
        if any_alert {
            return false;
        }
        self.volume_display = true;
        self.indicators.mic_mute = true;
        self.indicators.low_battery = true;
        self.indicators.rf_disconnect = true;
        true
    }

    pub fn set_all_off_mode(&mut self) {
        self.all_lights_enabled = false;
        self.stealth_mode = false;
    }

    /// Restore factory defaults for the Volume Control Rotary Knob only.
    pub fn restore_knob_defaults(&mut self) {
        self.set_normal_mode();
        if self.brightness == 0 {
            self.brightness = default_brightness();
        }
        self.ring_enabled = true;
        self.ring_mode = RingLightMode::Solid;
        self.ring_color = FACTORY_RING_COLOR;
    }

    /// Restore factory defaults for all 6 individual station buttons only.
    pub fn restore_button_defaults(&mut self) {
        self.set_normal_mode();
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

    /// Returns true if every permanent light on the station is dark at rest (Off, Stealth, or 0%).
    pub fn is_fully_off(&self) -> bool {
        match self.mode() {
            StationLightingMode::Off | StationLightingMode::Stealth => true,
            StationLightingMode::Normal => {
                if self.brightness == 0 {
                    return true;
                }
                let any_btn = self.buttons_enabled
                    && (0..STATION_BUTTON_COUNT)
                        .any(|i| self.button_enabled[i] && self.button_colors[i] != [0, 0, 0]);
                !self.ring_enabled && !any_btn
            }
        }
    }

    /// Whether volume changes (station wheel or headset buttons) should be shown on the volume
    /// control circle right now: controlled by `indicators.volume` while lights are on (default
    /// `true`), and by `volume_display` while dark (Off or Stealth, default `false`).
    pub fn shows_volume(&self) -> bool {
        match self.mode() {
            StationLightingMode::Normal => self.brightness > 0 && self.indicators.volume,
            StationLightingMode::Stealth | StationLightingMode::Off => self.volume_display,
        }
    }

    /// Whether Smart RGB event cues (beyond legacy off-mode `volume_display`) are allowed to run.
    pub fn allows_smart_cues(&self) -> bool {
        match self.mode() {
            StationLightingMode::Normal => self.brightness > 0,
            StationLightingMode::Stealth => true,
            StationLightingMode::Off => false,
        }
    }

    /// Whether Mic mute and Sidetone key indicators should hold steady on top of permanent button
    /// colors. Always `false` in Stealth and Off modes so there is zero persistent light leakage.
    pub fn steady_keys_active(&self) -> bool {
        self.mode() == StationLightingMode::Normal
            && self.brightness > 0
            && self.indicators.steady_in_normal
    }

    /// Station brightness used when a brief indicator wakes an otherwise dark station.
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

    /// Effective permanent RGB values for the 6 individual buttons (`[0, 0, 0]` when off or Stealth).
    pub fn effective_button_colors(&self) -> [[u8; 3]; STATION_BUTTON_COUNT] {
        if self.mode() != StationLightingMode::Normal
            || !self.buttons_enabled
            || self.brightness == 0
        {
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

/// Game focus and Chat focus jump positions of the removed Headset page focus buttons.
/// Nothing uses them any more; the `[chat_mix]` section is kept so config files keep loading and
/// round-trip unchanged.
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
}

/// Default per-slot indicator colors (sRGB) for slots 1..=3.
pub const DEFAULT_SLOT_COLORS: [[u8; 3]; ONBOARD_EQ_SLOT_COUNT] = [
    [255, 46, 77], // Slot 1: HyperX Red
    [0, 220, 255], // Slot 2: Cyan
    [255, 165, 0], // Slot 3: Amber
];

/// Configuration for one onboard hardware EQ slot (1..=3).
///
/// `gains_db: None` indicates the slot has not been explicitly configured by the user yet;
/// the app reads and displays the headset's real curve without flashing defaults over it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProfileSlotConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gains_db: Option<[f32; 10]>,
    #[serde(default = "default_slot_color")]
    pub color: [u8; 3],
}

fn default_slot_color() -> [u8; 3] {
    DEFAULT_SLOT_COLORS[0]
}

impl ProfileSlotConfig {
    pub fn default_for(slot: u8) -> Self {
        let idx = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8) as usize - 1;
        Self {
            name: format!("Slot {}", idx + 1),
            gains_db: None,
            color: DEFAULT_SLOT_COLORS[idx],
        }
    }

    pub fn display_name(&self, slot: u8) -> String {
        let trimmed = self.name.trim();
        if trimmed.is_empty() {
            format!("Slot {}", slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8))
        } else {
            trimmed.to_owned()
        }
    }
}

pub fn default_profile_slots() -> [ProfileSlotConfig; ONBOARD_EQ_SLOT_COUNT] {
    [
        ProfileSlotConfig::default_for(1),
        ProfileSlotConfig::default_for(2),
        ProfileSlotConfig::default_for(3),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    /// Master EQ switch. When false, flat 0.0 dB bypass is applied to hardware DSP while
    /// preserving `gains_db` so toggling back on restores your exact curve.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Human-readable name of the active equalizer preset.
    pub preset_name: String,
    /// Active onboard EQ slot on the HyperX Cloud Alpha 2 Wireless (1..=3).
    #[serde(default = "default_onboard_slot")]
    pub onboard_slot: u8,
    /// When false (default), physical station wheel profile changes are followed.
    /// When true, the daemon restores `onboard_slot` if the physical slot changes.
    /// Set by hand in `config.toml`; the app has no switch for it.
    #[serde(default)]
    pub lock_active_profile: bool,
    /// Whether to request hardware depop ramp when updating onboard EQ bands.
    #[serde(default = "default_with_depop")]
    pub with_depop: bool,
    /// 10-band gains in dB (clamped to ±8.0 dB, 0.1 dB hardware resolution) for:
    /// [32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000] Hz.
    pub gains_db: [f32; 10],
    /// Lower every curve written to a slot so its loudest band sits at 0 dB ("Prevent clipping").
    /// Stored curves keep the user's shape. Missing in configs written by 1.1.0, which load with
    /// it off so nobody's loudness changes silently; fresh configs turn it on.
    #[serde(default)]
    pub prevent_clipping: bool,
    /// Show a Windows notification once when the headset battery drops below 15 % while not
    /// charging. On by default, also for configs written before the setting existed.
    #[serde(default = "default_true")]
    pub low_battery_notification: bool,
    /// Headset notification sound mode (Tone / Beep vs Voice).
    #[serde(default)]
    pub prompt_mode: PromptSoundMode,
    /// User-saved custom presets.
    #[serde(default)]
    pub custom_presets: Vec<SavedPreset>,
    /// Base station LED lighting configuration (volume control circle + 6 individual buttons).
    #[serde(default = "upgrade_lighting")]
    pub lighting: StationLightingConfig,
    /// Unused since the focus buttons were removed; still parsed and saved (see the type).
    #[serde(default)]
    pub chat_mix: ChatMixFocusConfig,
    /// Per-slot names, optional desired curves, and indicator colors for onboard slots 1..=3.
    /// Absent in legacy single-slot configs (migrated to `onboard_slot` without cloning).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_slots: Option<[ProfileSlotConfig; ONBOARD_EQ_SLOT_COUNT]>,
    /// Optional PC global keyboard shortcuts (disabled by default; require HyperX EQ tray).
    #[serde(default)]
    pub shortcuts: GlobalShortcutsConfig,
    /// Per-game slots: apps that switch the headset to a slot while they are in front (off by
    /// default; missing in configs written by 1.1.0).
    #[serde(default)]
    pub auto_slots: AutoSlotsConfig,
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
            lock_active_profile: false,
            with_depop: default_with_depop(),
            gains_db: DEFAULT_PRESET_GAINS,
            prevent_clipping: true,
            low_battery_notification: true,
            prompt_mode: PromptSoundMode::Tone,
            custom_presets: Vec::new(),
            lighting: StationLightingConfig::default(),
            chat_mix: ChatMixFocusConfig::default(),
            profile_slots: Some(default_profile_slots()),
            shortcuts: GlobalShortcutsConfig::default(),
            auto_slots: AutoSlotsConfig::default(),
        }
    }
}

impl Config {
    /// Gains to program into the headset hardware DSP (all 0.0 dB when EQ is disabled).
    pub fn effective_gains(&self) -> [f32; 10] {
        if self.enabled {
            self.gains_to_write(&self.gains_db)
        } else {
            [0.0; 10]
        }
    }

    /// Gains actually written to a slot for the stored curve `gains`: lowered so the loudest band
    /// sits at 0 dB while Prevent clipping is on, unchanged otherwise. Every slot write and every
    /// "is this slot already written?" check goes through here.
    pub fn gains_to_write(&self, gains: &[f32; 10]) -> [f32; 10] {
        if self.prevent_clipping {
            with_headroom(gains)
        } else {
            *gains
        }
    }

    /// Return the effective configuration for onboard slot `1..=3`.
    /// For unmigrated legacy configs (`profile_slots == None`), maps legacy top-level
    /// `preset_name`/`gains_db` ONLY onto `self.onboard_slot` and leaves the other slots unmanaged.
    pub fn slot_config(&self, slot: u8) -> ProfileSlotConfig {
        let clamped = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let idx = clamped as usize - 1;
        if let Some(slots) = &self.profile_slots {
            let mut s = slots[idx].clone();
            if s.name.trim().is_empty() {
                s.name = format!("Slot {clamped}");
            }
            return s;
        }
        let mut s = ProfileSlotConfig::default_for(clamped);
        if clamped == self.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8) {
            if !self.preset_name.trim().is_empty() {
                s.name = self.preset_name.trim().to_owned();
            }
            s.gains_db = Some(self.gains_db);
        }
        s
    }

    /// Ensure `profile_slots` is initialized, migrating a legacy single-slot config onto its
    /// corresponding `onboard_slot` without cloning to the other two slots.
    pub fn ensure_profile_slots_mut(&mut self) -> &mut [ProfileSlotConfig; ONBOARD_EQ_SLOT_COUNT] {
        if self.profile_slots.is_none() {
            let mut slots = default_profile_slots();
            let active = self.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
            let idx = active as usize - 1;
            if !self.preset_name.trim().is_empty() {
                slots[idx].name = self.preset_name.trim().to_owned();
            }
            slots[idx].gains_db = Some(self.gains_db);
            self.profile_slots = Some(slots);
        }
        self.profile_slots.as_mut().unwrap()
    }

    pub fn slot_name(&self, slot: u8) -> String {
        self.slot_config(slot).display_name(slot)
    }

    pub fn slot_color(&self, slot: u8) -> [u8; 3] {
        self.slot_config(slot).color
    }

    pub fn slot_desired_gains(&self, slot: u8) -> Option<[f32; 10]> {
        self.slot_config(slot).gains_db
    }

    pub fn set_slot_name(&mut self, slot: u8, name: impl Into<String>) {
        let clamped = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let trimmed = name.into().trim().to_owned();
        let effective = if trimmed.is_empty() {
            format!("Slot {clamped}")
        } else {
            trimmed
        };
        self.ensure_profile_slots_mut()[clamped as usize - 1].name = effective.clone();
        if clamped == self.onboard_slot {
            self.preset_name = effective;
        }
    }

    pub fn set_slot_color(&mut self, slot: u8, color: [u8; 3]) {
        let clamped = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        self.ensure_profile_slots_mut()[clamped as usize - 1].color = color;
    }

    /// Store a desired curve and label for a specific onboard slot without touching the others.
    pub fn set_slot_curve(&mut self, slot: u8, name: impl Into<String>, gains_db: [f32; 10]) {
        let clamped = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let gains = gains_db.map(|g| g.clamp(MIN_GAIN_DB, MAX_GAIN_DB));
        let name = name.into();
        let display_name = {
            let entry = &mut self.ensure_profile_slots_mut()[clamped as usize - 1];
            if !name.trim().is_empty() {
                entry.name = name.trim().to_owned();
            }
            entry.gains_db = Some(gains);
            entry.display_name(clamped)
        };
        if clamped == self.onboard_slot {
            self.preset_name = display_name;
            self.gains_db = gains;
        }
    }

    /// Mirror top-level `preset_name` and `gains_db` into the active `profile_slots` entry.
    pub fn sync_active_slot_from_top_level(&mut self) {
        let active = self.onboard_slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let name = self.preset_name.clone();
        let gains = self.gains_db;
        self.set_slot_curve(active, name, gains);
    }

    /// Switch the active slot in config and load its stored curve (or `hardware_gains` fallback)
    /// into top-level `preset_name` and `gains_db` without modifying other slots.
    pub fn select_active_slot(&mut self, slot: u8, hardware_gains: Option<[f32; 10]>) {
        let clamped = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        self.ensure_profile_slots_mut();
        self.onboard_slot = clamped;
        let current = self.slot_config(clamped);
        let effective_gains = current
            .gains_db
            .or(hardware_gains)
            .unwrap_or(DEFAULT_PRESET_GAINS);
        let default_label = format!("Slot {clamped}");
        let name = if current.name.trim().is_empty() || current.name.trim() == default_label {
            self.matching_preset_name(&effective_gains)
                .unwrap_or(default_label)
        } else {
            current.name.trim().to_owned()
        };
        self.preset_name = name;
        self.gains_db = effective_gains.map(|g| g.clamp(MIN_GAIN_DB, MAX_GAIN_DB));
    }

    /// Adopt hardware-read gains for a slot that has no local desired override yet.
    /// Preserves any user-edited slot name and never writes defaults over hardware.
    pub fn adopt_hardware_slot_if_unmanaged(&mut self, slot: u8, hardware_gains: [f32; 10]) {
        let clamped = slot.clamp(1, ONBOARD_EQ_SLOT_COUNT as u8);
        let gains = hardware_gains.map(|g| g.clamp(MIN_GAIN_DB, MAX_GAIN_DB));
        let matched = self.matching_preset_name(&gains);
        let default_label = format!("Slot {clamped}");
        let entry = &mut self.ensure_profile_slots_mut()[clamped as usize - 1];
        if entry.gains_db.is_none() {
            entry.gains_db = Some(gains);
            if (entry.name.trim().is_empty() || entry.name.trim() == default_label)
                && let Some(preset) = matched
            {
                entry.name = preset;
            }
        }
        if clamped == self.onboard_slot {
            let active = self.slot_config(clamped);
            self.preset_name = active.display_name(clamped);
            if let Some(g) = active.gains_db {
                self.gains_db = g;
            }
        }
    }

    /// Find a custom or built-in preset whose gains match `gains` within 0.05 dB on every band.
    pub fn matching_preset_name(&self, gains: &[f32; 10]) -> Option<String> {
        let matches = |candidate: &[f32; 10]| {
            (0..10).all(|i| (candidate[i] - gains[i]).abs() < 0.05)
        };
        if let Some(custom) = self.custom_presets.iter().find(|p| matches(&p.gains_db)) {
            return Some(custom.name.clone());
        }
        BUILTIN_PRESETS
            .iter()
            .find(|p| matches(&p.gains_db))
            .map(|p| p.name.to_owned())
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
        // Tests never read or write the real settings or backups, even through a path they do not
        // expect to reach (a mutated test once overwrote the user's config.toml).
        if cfg!(test) {
            return std::env::temp_dir().join(format!("hyperx-eq-test-{}", std::process::id()));
        }
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("hyperx-eq")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    pub fn backup_dir() -> PathBuf {
        Self::config_dir().join("backups")
    }

    pub fn from_toml_str(text: &str) -> Result<Self, String> {
        let mut cfg: Config =
            toml::from_str(text).map_err(|e| format!("Failed to parse config: {e}"))?;
        if !(1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(&cfg.onboard_slot) {
            cfg.onboard_slot = 1;
        }
        for g in &mut cfg.gains_db {
            *g = g.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
        }
        // Migrate legacy single-slot config onto its corresponding slot without cloning to others.
        let migrated = cfg.profile_slots.is_none();
        let slots = cfg.ensure_profile_slots_mut();
        for (i, slot) in slots.iter_mut().enumerate() {
            if slot.name.trim().is_empty() {
                slot.name = format!("Slot {}", i + 1);
            }
            if let Some(gains) = &mut slot.gains_db {
                for g in gains.iter_mut() {
                    *g = g.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                }
            }
        }
        if !migrated {
            let active = cfg.slot_config(cfg.onboard_slot);
            if let Some(gains) = active.gains_db {
                cfg.gains_db = gains;
            }
            if !active.name.trim().is_empty() && cfg.preset_name.trim().is_empty() {
                cfg.preset_name = active.display_name(cfg.onboard_slot);
            }
        }
        cfg.rename_old_builtin_presets();
        cfg.lighting.brightness = cfg.lighting.brightness.min(100);
        if cfg.lighting.stealth_mode {
            cfg.lighting.all_lights_enabled = false;
        }
        cfg.lighting.indicators = cfg.lighting.indicators.sanitized();
        cfg.chat_mix = cfg.chat_mix.sanitized();
        cfg.shortcuts = cfg.shortcuts.sanitized();
        Ok(cfg)
    }

    /// An active preset or slot still named after a renamed built-in preset gets the new name, so
    /// it matches that preset again instead of showing as edited. Skipped when the user saved a
    /// preset of their own under the old or the new name.
    fn rename_old_builtin_presets(&mut self) {
        for (old, new) in RENAMED_BUILTIN_PRESETS {
            if self
                .custom_presets
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(old) || p.name.eq_ignore_ascii_case(new))
            {
                continue;
            }
            if self.preset_name.trim().eq_ignore_ascii_case(old) {
                self.preset_name = new.to_owned();
            }
            for slot in self.profile_slots.iter_mut().flatten() {
                if slot.name.trim().eq_ignore_ascii_case(old) {
                    slot.name = new.to_owned();
                }
            }
        }
    }

    pub fn load_or_create() -> Result<Self, String> {
        let path = Self::config_path();
        if path.exists() {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
            Self::from_toml_str(&text)
                .map_err(|e| format!("Failed to parse {}: {e}", path.display()))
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

/// Round to the headset's 0.1 dB step.
fn tenth(db: f32) -> f32 {
    (db * 10.0).round() / 10.0
}

/// How far `gains` must be lowered so the loudest band sits at 0 dB; 0 when no band is above 0 dB.
pub fn headroom_shift_db(gains: &[f32; 10]) -> f32 {
    gains
        .iter()
        .map(|&g| tenth(g))
        .fold(f32::NEG_INFINITY, f32::max)
        .max(0.0)
}

/// Lower the whole curve by [`headroom_shift_db`], so boosted bands cannot push loud sounds past
/// full scale in the headset DSP. Differences between bands are kept; a band pushed below
/// −8 dB is clamped there. Curves with no band above 0 dB come back unchanged.
pub fn with_headroom(gains: &[f32; 10]) -> [f32; 10] {
    let shift = headroom_shift_db(gains);
    if shift == 0.0 {
        return *gains;
    }
    gains.map(|g| tenth(tenth(g) - shift).clamp(MIN_GAIN_DB, MAX_GAIN_DB))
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
    extract_preset_from_json(&read_ngenuity_preferences(preferences_path)?, preset_name)
}

/// Names of the presets in NGENUITY's `preferences.json` that can be imported (10 bands), each
/// once, in the order NGENUITY stores them.
pub fn ngenuity_preset_names(preferences_path: &Path) -> Result<Vec<String>, String> {
    let root = parse_ngenuity_json(&read_ngenuity_preferences(preferences_path)?)?;
    let mut seen: Vec<&str> = Vec::new();
    let mut names = Vec::new();
    for preset in ngenuity_equalizer_presets(&root)? {
        let name = preset.get("Name").and_then(|v| v.as_str()).unwrap_or("");
        if name.trim().is_empty() || seen.iter().any(|s| s.eq_ignore_ascii_case(name)) {
            continue;
        }
        // Importing by name takes the first preset with that name, so only that one counts.
        seen.push(name);
        if ngenuity_preset_gains(preset, name).is_ok() {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

fn read_ngenuity_preferences(preferences_path: &Path) -> Result<Vec<u8>, String> {
    let raw_b64 = fs::read_to_string(preferences_path)
        .map_err(|e| format!("Failed to read {}: {e}", preferences_path.display()))?;
    decode_base64(raw_b64.trim())
}

fn parse_ngenuity_json(json_bytes: &[u8]) -> Result<serde_json::Value, String> {
    serde_json::from_slice(json_bytes).map_err(|e| format!("Invalid NGENUITY JSON: {e}"))
}

/// Every equalizer preset in NGENUITY's preferences, in file order.
fn ngenuity_equalizer_presets(root: &serde_json::Value) -> Result<Vec<&serde_json::Value>, String> {
    let profiles = root
        .get("_profiles")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Missing `_profiles` in NGENUITY preferences".to_string())?;
    Ok(profiles
        .iter()
        .filter_map(|profile| profile.get("_deviceStorages").and_then(|v| v.as_array()))
        .flatten()
        .filter_map(|dev| dev.get("AllStorages").and_then(|v| v.as_array()))
        .flatten()
        .filter_map(|item| item.get("EqualizerPresets").and_then(|v| v.as_array()))
        .flatten()
        .collect())
}

fn ngenuity_preset_gains(preset: &serde_json::Value, preset_name: &str) -> Result<[f32; 10], String> {
    let bands = preset
        .get("BandsCollection")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("Preset `{preset_name}` has no BandsCollection"))?;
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
            .ok_or_else(|| format!("Band {i} missing Gain"))? as f32;
    }
    Ok(gains)
}

pub fn extract_preset_from_json(json_bytes: &[u8], preset_name: &str) -> Result<[f32; 10], String> {
    let root = parse_ngenuity_json(json_bytes)?;
    let preset = ngenuity_equalizer_presets(&root)?
        .into_iter()
        .find(|preset| {
            let name = preset.get("Name").and_then(|v| v.as_str()).unwrap_or("");
            name.eq_ignore_ascii_case(preset_name)
        })
        .ok_or_else(|| format!("Preset `{preset_name}` not found in NGENUITY preferences"))?;
    ngenuity_preset_gains(preset, preset_name)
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
        // Prevent clipping (on in fresh configs) lowers the +4 dB peak to 0 dB.
        assert_eq!(cfg.effective_gains()[0], 0.0);
        assert_eq!(cfg.effective_gains()[1], -4.0);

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
    fn configs_saved_with_the_removed_microphone_presets_still_load_and_drop_them() {
        let old = r#"
            preset_name = "Late night"
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]

            [microphone_presets.gaming]
            gain = 12
            monitoring = true
            sidetone = 7
        "#;
        let cfg: Config = toml::from_str(old).unwrap();
        assert_eq!(cfg.preset_name, "Late night");
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(!text.contains("microphone_presets"));
    }

    #[test]
    fn legacy_single_slot_config_migrates_only_to_its_slot_without_cloning() {
        let legacy = r#"
            enabled = true
            preset_name = "My Legacy Curve"
            onboard_slot = 2
            gains_db = [5.0, 3.0, 1.0, 0.0, -1.0, 0.0, 1.5, 2.5, 3.0, 4.0]

            [[custom_presets]]
            name = "My Legacy Curve"
            gains_db = [5.0, 3.0, 1.0, 0.0, -1.0, 0.0, 1.5, 2.5, 3.0, 4.0]
        "#;
        let cfg = Config::from_toml_str(legacy).unwrap();
        assert!(!cfg.lock_active_profile, "Follow mode must be default");
        assert_eq!(cfg.onboard_slot, 2);
        assert_eq!(cfg.slot_name(2), "My Legacy Curve");
        assert_eq!(
            cfg.slot_desired_gains(2),
            Some([5.0, 3.0, 1.0, 0.0, -1.0, 0.0, 1.5, 2.5, 3.0, 4.0])
        );
        // Slots 1 and 3 must stay unmanaged (None), never cloned from slot 2!
        assert_eq!(cfg.slot_desired_gains(1), None);
        assert_eq!(cfg.slot_desired_gains(3), None);
        assert_eq!(cfg.slot_name(1), "Slot 1");
        assert_eq!(cfg.slot_name(3), "Slot 3");
        assert_eq!(cfg.custom_presets.len(), 1);

        // Fresh default config starts with all three slots unmanaged so real curves are not overwritten.
        let fresh = Config::default();
        assert!(!fresh.lock_active_profile);
        assert_eq!(fresh.slot_desired_gains(1), None);
        assert_eq!(fresh.slot_desired_gains(2), None);
        assert_eq!(fresh.slot_desired_gains(3), None);

        // Round-trip three distinct slots with custom names, colors, and lock preference.
        let mut multi = cfg;
        multi.set_slot_curve(1, "Music", [4.0, 3.0, 1.0, 0.0, 0.0, 0.5, 1.0, 2.0, 2.5, 3.0]);
        multi.set_slot_curve(3, "Cinema", [5.0, 4.0, 2.0, 0.5, -0.5, 0.0, 0.5, 1.0, 1.0, 0.5]);
        multi.set_slot_color(2, [165, 0, 255]);
        multi.lock_active_profile = true;
        let serialized = toml::to_string_pretty(&multi).unwrap();
        let reloaded = Config::from_toml_str(&serialized).unwrap();
        assert_eq!(reloaded, multi);
        assert_eq!(reloaded.slot_color(2), [165, 0, 255]);
        assert!(reloaded.lock_active_profile);
    }

    #[test]
    fn smart_indicators_preserve_upgrade_defaults_and_sanitize_stealth_and_keys() {
        // Legacy lights-on config: preserves volume feedback, keeps all new cues opt-in.
        let legacy_on = r#"
            preset_name = "Flat"
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]

            [lighting]
            all_lights_enabled = true
            brightness = 60
        "#;
        let cfg = Config::from_toml_str(legacy_on).unwrap();
        assert_eq!(cfg.lighting.mode(), StationLightingMode::Normal);
        assert!(cfg.lighting.shows_volume());
        assert!(!cfg.lighting.stealth_mode);
        assert!(!cfg.lighting.indicators.mic_mute);
        assert!(!cfg.lighting.indicators.sidetone);
        assert!(!cfg.lighting.indicators.chat_mix);
        assert!(!cfg.lighting.indicators.profile_switch);
        assert!(!cfg.lighting.indicators.battery_check);
        assert!(!cfg.lighting.indicators.low_battery);
        assert!(!cfg.lighting.indicators.rf_disconnect);
        assert!(!cfg.lighting.indicators.charging_complete);
        assert_eq!(cfg.lighting.indicators.mic_mute_key_choice(), StatusKeyChoice::Auto);
        assert_eq!(cfg.lighting.indicators.sidetone_key_choice(), StatusKeyChoice::Auto);

        // Legacy dark config with volume_display = true keeps volume feedback and blocks new cues.
        let legacy_off = r#"
            preset_name = "Flat"
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]

            [lighting]
            all_lights_enabled = false
            volume_display = true
        "#;
        let dark = Config::from_toml_str(legacy_off).unwrap();
        assert_eq!(dark.lighting.mode(), StationLightingMode::Off);
        assert!(dark.lighting.is_fully_off());
        assert!(dark.lighting.shows_volume());
        assert!(!dark.lighting.allows_smart_cues());
        assert!(!dark.lighting.steady_keys_active());

        // Stealth mode keeps station dark at rest, disables steady keys, and clamps bad key numbers
        // (0 means automatic).
        let stealth_toml = r#"
            preset_name = "Flat"
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]

            [lighting]
            all_lights_enabled = true
            stealth_mode = true
            brightness = 70
            volume_display = true

            [lighting.indicators]
            mic_mute = true
            sidetone = true
            steady_in_normal = true
            chat_mix = true
            mic_mute_key = 0
            sidetone_key = 99
        "#;
        let stealth = Config::from_toml_str(stealth_toml).unwrap();
        assert_eq!(stealth.lighting.mode(), StationLightingMode::Stealth);
        assert!(!stealth.lighting.all_lights_enabled);
        assert!(stealth.lighting.is_fully_off());
        assert!(stealth.lighting.allows_smart_cues());
        assert!(!stealth.lighting.steady_keys_active());
        assert_eq!(stealth.lighting.effective_button_colors(), [[0, 0, 0]; 6]);
        assert_eq!(stealth.lighting.indicators.mic_mute_key_choice(), StatusKeyChoice::Auto);
        assert_eq!(stealth.lighting.indicators.sidetone_key, 6);

        // Roundtrip serialization preserves Stealth and every independent cue toggle.
        let serialized = toml::to_string_pretty(&stealth).unwrap();
        let reparsed = Config::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed.lighting, stealth.lighting);
    }

    #[test]
    fn global_shortcuts_start_disabled_roundtrip_and_deduplicate_actions() {
        use crate::shortcuts::{ShortcutAction, ShortcutCombo, ShortcutKey, ShortcutModifiers};

        // Legacy config without `[shortcuts]` defaults to disabled with no bindings.
        let legacy = r#"
            preset_name = "Flat"
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        "#;
        let parsed = Config::from_toml_str(legacy).unwrap();
        assert!(!parsed.shortcuts.enabled);
        assert!(parsed.shortcuts.bindings.is_empty());

        // Configured shortcuts roundtrip cleanly through TOML.
        let mut cfg = Config::default();
        cfg.shortcuts.enabled = true;
        cfg.shortcuts.set_binding(
            ShortcutAction::MuteMicrophone,
            ShortcutCombo::new(ShortcutModifiers::new(true, true, false, false), ShortcutKey::M),
            true,
        );
        cfg.shortcuts.set_binding(
            ShortcutAction::ChatMixCenter,
            ShortcutCombo::new(ShortcutModifiers::new(true, true, false, false), ShortcutKey::Num0),
            false,
        );
        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let reparsed = Config::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed.shortcuts, cfg.shortcuts);

        // Hand-edited duplicate action rows keep the first occurrence in canonical order.
        let dup_toml = format!(
            "{serialized}\n[[shortcuts.bindings]]\naction = \"MuteMicrophone\"\nenabled = false\n[shortcuts.bindings.combo]\nkey = \"Z\"\n[shortcuts.bindings.combo.modifiers]\nctrl = true\n"
        );
        let cleaned = Config::from_toml_str(&dup_toml).unwrap();
        assert_eq!(cleaned.shortcuts.bindings.len(), 2);
        assert_eq!(
            cleaned
                .shortcuts
                .binding_for(ShortcutAction::MuteMicrophone)
                .unwrap()
                .combo
                .key,
            ShortcutKey::M
        );
    }

    // ---- WP-B: Headset page ----

    #[test]
    fn configs_with_the_removed_chat_mix_focus_section_still_load_and_keep_it() {
        // A 1.1.0 config with custom focus steps from the removed Customize picker.
        let old = r#"
            enabled = true
            preset_name = "Flat"
            onboard_slot = 1
            gains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]

            [chat_mix]
            game_focus = -5
            chat_focus = 2
        "#;
        let cfg = Config::from_toml_str(old).unwrap();
        assert_eq!(cfg.preset_name, "Flat");
        assert_eq!(cfg.chat_mix.game_focus, -5);
        assert_eq!(cfg.chat_mix.chat_focus, 2);
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert!(saved.contains("[chat_mix]"));
        assert_eq!(Config::from_toml_str(&saved).unwrap(), cfg);

        // Hand-edited values out of range never stop the file from loading.
        let odd = old
            .replace("game_focus = -5", "game_focus = 7")
            .replace("chat_focus = 2", "chat_focus = -9");
        let cfg = Config::from_toml_str(&odd).unwrap();
        assert_eq!(cfg.chat_mix.game_focus, -1);
        assert_eq!(cfg.chat_mix.chat_focus, 1);
    }

    // ---- WP-A: EQ headroom and presets ----

    const CLEAN_V: [f32; 10] = [7.5, 5.8, 2.8, 0.2, 0.4, 1.2, 2.8, 5.0, 5.2, 6.8];
    const BASS_SLAM: [f32; 10] = [8.0, 6.5, 3.5, 0.5, 0.5, 1.2, 2.6, 4.8, 5.4, 7.0];

    fn peak(gains: &[f32; 10]) -> f32 {
        gains.iter().copied().fold(f32::NEG_INFINITY, f32::max)
    }

    #[test]
    fn headroom_moves_the_peak_to_zero_keeps_the_shape_and_clamps_at_minus_eight() {
        assert_eq!(headroom_shift_db(&CLEAN_V), 7.5);
        let shifted = with_headroom(&CLEAN_V);
        assert_eq!(peak(&shifted), 0.0);
        assert_eq!(
            shifted,
            [0.0, -1.7, -4.7, -7.3, -7.1, -6.3, -4.7, -2.5, -2.3, -0.7]
        );
        for i in 0..10 {
            for j in 0..10 {
                let before = CLEAN_V[i] - CLEAN_V[j];
                let after = shifted[i] - shifted[j];
                assert!((before - after).abs() < 1e-4, "bands {i} and {j}: {before} vs {after}");
            }
        }

        // Curves whose loudest band is at or below 0 dB are never moved.
        let quiet = [-3.0, -2.0, -1.0, 0.0, -0.5, -1.5, -2.5, -3.5, -6.0, -8.0];
        for curve in [quiet, [0.0; 10], [-8.0; 10], [-0.3; 10]] {
            assert_eq!(headroom_shift_db(&curve), 0.0);
            assert_eq!(with_headroom(&curve), curve);
        }

        // Bands pushed below the hardware floor stop at -8 dB; the rest keep their spacing.
        let wide = [8.0, 4.0, 0.0, -4.0, -8.0, -8.0, 0.0, 2.0, 6.0, 8.0];
        assert_eq!(
            with_headroom(&wide),
            [0.0, -4.0, -8.0, -8.0, -8.0, -8.0, -8.0, -6.0, -2.0, 0.0]
        );

        // Imported curves with extra decimals land on the 0.1 dB grid, peak at exactly 0 dB.
        let imported = [7.04, 5.01, 2.46, 0.93, 0.58, 1.12, 2.27, 3.64, 5.32, 6.88];
        let shifted = with_headroom(&imported);
        assert_eq!(peak(&shifted), 0.0);
        for (i, g) in shifted.iter().enumerate() {
            assert_eq!((g * 10.0).round() / 10.0, *g, "band {i} is off the 0.1 dB grid");
            assert!((g - (imported[i] - 7.04)).abs() <= 0.11, "band {i}: {g}");
        }
    }

    #[test]
    fn prevent_clipping_is_off_for_1_1_0_configs_on_for_fresh_ones_and_only_shapes_written_bytes() {
        // A config written by 1.1.0 has no `prevent_clipping` key: it loads with the setting off
        // and its curve is written exactly as stored.
        let v1_1_0 = r#"
            enabled = true
            preset_name = "Alpha 2 Clean V"
            onboard_slot = 1
            lock_active_profile = false
            with_depop = true
            gains_db = [7.5, 5.8, 2.8, 0.2, 0.4, 1.2, 2.8, 5.0, 5.2, 6.8]
            prompt_mode = "Tone"
        "#;
        let old = Config::from_toml_str(v1_1_0).unwrap();
        assert!(!old.prevent_clipping);
        assert_eq!(old.gains_to_write(&CLEAN_V), CLEAN_V);
        assert_eq!(old.effective_gains(), CLEAN_V);

        // Fresh configs start with it on, and it survives a save.
        let fresh = Config::default();
        assert!(fresh.prevent_clipping);
        let text = toml::to_string_pretty(&fresh).unwrap();
        assert!(text.contains("prevent_clipping = true"));
        assert!(Config::from_toml_str(&text).unwrap().prevent_clipping);

        // On: the written bytes are shifted, the stored curve keeps the user's shape.
        let mut on = old.clone();
        on.prevent_clipping = true;
        assert_eq!(on.gains_to_write(&CLEAN_V), with_headroom(&CLEAN_V));
        assert_eq!(on.effective_gains(), with_headroom(&CLEAN_V));
        assert_eq!(on.gains_db, CLEAN_V);
        assert_eq!(on.slot_desired_gains(1), Some(CLEAN_V));
        on.enabled = false;
        assert_eq!(on.effective_gains(), [0.0; 10]);
    }

    #[test]
    fn configs_naming_removed_or_renamed_presets_still_load_and_keep_their_curves() {
        assert!(BUILTIN_PRESETS.iter().all(|p| p.name != "Alpha 2 Bass Slam"));
        assert!(BUILTIN_PRESETS.iter().all(|p| p.name != "Harman Reference"));
        let balanced = BUILTIN_PRESETS.iter().find(|p| p.name == "Balanced").unwrap();
        assert_eq!(
            balanced.gains_db,
            [2.8, 2.2, 0.5, -1.2, -0.4, 0.2, 1.4, 2.2, 1.0, -0.5]
        );
        // Subtitles describe the sound; they do not claim a measurement.
        for p in BUILTIN_PRESETS {
            let s = p.subtitle.to_ascii_lowercase();
            for claim in ["khz", "dip", "fixed", "harman", "reference", "studio"] {
                assert!(!s.contains(claim), "{}: {}", p.name, p.subtitle);
            }
        }

        // Active preset named after the removed built-in, in a 1.1.0 multi-slot config.
        let active = r#"
            preset_name = "Alpha 2 Bass Slam"
            onboard_slot = 2
            gains_db = [8.0, 6.5, 3.5, 0.5, 0.5, 1.2, 2.6, 4.8, 5.4, 7.0]

            [[profile_slots]]
            name = "Harman Reference"
            gains_db = [2.8, 2.2, 0.5, -1.2, -0.4, 0.2, 1.4, 2.2, 1.0, -0.5]

            [[profile_slots]]
            name = "Alpha 2 Bass Slam"
            gains_db = [8.0, 6.5, 3.5, 0.5, 0.5, 1.2, 2.6, 4.8, 5.4, 7.0]

            [[profile_slots]]
            name = "Slot 3"
        "#;
        let cfg = Config::from_toml_str(active).unwrap();
        assert_eq!(cfg.preset_name, "Alpha 2 Bass Slam");
        assert_eq!(cfg.gains_db, BASS_SLAM);
        assert_eq!(cfg.slot_name(2), "Alpha 2 Bass Slam");
        assert_eq!(cfg.slot_desired_gains(2), Some(BASS_SLAM));
        // The renamed built-in's slot now carries its new name (WP-G).
        assert_eq!(cfg.slot_name(1), "Balanced");
        assert_eq!(cfg.slot_desired_gains(3), None);
        assert!(!cfg.prevent_clipping);

        // A saved version of the removed built-in becomes an ordinary preset of the user's.
        let custom = r#"
            preset_name = "Alpha 2 Bass Slam"
            gains_db = [8.0, 6.5, 3.5, 0.5, 0.5, 1.2, 2.6, 4.8, 5.4, 7.0]

            [[custom_presets]]
            name = "Alpha 2 Bass Slam"
            gains_db = [8.0, 6.5, 3.5, 0.5, 0.5, 1.2, 2.6, 4.8, 5.4, 7.0]
        "#;
        let cfg = Config::from_toml_str(custom).unwrap();
        assert_eq!(cfg.saved_gains_for_preset("Alpha 2 Bass Slam"), Some(BASS_SLAM));
        assert!(!cfg.is_current_preset_modified());
        assert_eq!(cfg.slot_desired_gains(1), Some(BASS_SLAM));
        let reloaded = Config::from_toml_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(reloaded.custom_presets, cfg.custom_presets);
    }

    // ---- Review wave 1: configs written by 1.1.0 ----

    /// Files written by 1.1.0's `Config::save` (generated with the 1.1.0 code): its first-run
    /// config, and one with every section edited.
    const V1_1_0_FRESH: &str = include_str!("testdata/config-1.1.0-fresh.toml");
    const V1_1_0_CUSTOMIZED: &str = include_str!("testdata/config-1.1.0-customized.toml");

    /// Every key of `old` is still in `new`, with the same value.
    fn assert_keeps_every_key(old: &toml::Value, new: &toml::Value, path: &str) {
        match (old, new) {
            (toml::Value::Table(old), toml::Value::Table(new)) => {
                for (key, value) in old {
                    let Some(kept) = new.get(key) else {
                        panic!("{path}.{key} is lost");
                    };
                    assert_keeps_every_key(value, kept, &format!("{path}.{key}"));
                }
            }
            (toml::Value::Array(old), toml::Value::Array(new)) => {
                assert_eq!(old.len(), new.len(), "{path} changes length");
                for (i, (value, kept)) in old.iter().zip(new).enumerate() {
                    assert_keeps_every_key(value, kept, &format!("{path}[{i}]"));
                }
            }
            _ => assert_eq!(old, new, "{path} changes"),
        }
    }

    #[test]
    fn configs_written_by_1_1_0_load_from_disk_and_save_without_losing_anything() {
        let dir = std::env::temp_dir().join(format!("hyperx-eq-v110-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut loaded = Vec::new();
        for (name, text) in [("fresh", V1_1_0_FRESH), ("customized", V1_1_0_CUSTOMIZED)] {
            // Read back from a file, as `load_or_create` does, never from the real %APPDATA%.
            let path = dir.join(format!("{name}.toml"));
            fs::write(&path, text).unwrap();
            let cfg = Config::from_toml_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert!(!cfg.prevent_clipping, "{name}: 1.1.0 users keep their loudness");

            let saved = toml::to_string_pretty(&cfg).unwrap();
            assert!(saved.contains("prevent_clipping = false"), "{name}");
            // The one intended change: the renamed built-in preset is called by its new name.
            let text = &text.replace("\"Harman Reference\"", "\"Balanced\"");
            let old: toml::Value = toml::from_str(text).unwrap();
            let new: toml::Value = toml::from_str(&saved).unwrap();
            assert_keeps_every_key(&old, &new, name);
            assert_eq!(Config::from_toml_str(&saved).unwrap(), cfg, "{name}");
            loaded.push(cfg);
        }
        let _ = fs::remove_dir_all(&dir);

        let fresh = &loaded[0];
        assert_eq!(fresh.preset_name, "Flat");
        assert_eq!(fresh.gains_db, [0.0; 10]);

        // Removed and renamed presets, the removed focus steps and the removed lock switch all
        // survive, and the curves written for them stay exactly as stored.
        let customized = &loaded[1];
        assert_eq!(customized.onboard_slot, 2);
        assert_eq!(customized.preset_name, "Balanced");
        assert_eq!(customized.slot_name(1), "Alpha 2 Bass Slam");
        assert_eq!(customized.slot_desired_gains(1), Some(BASS_SLAM));
        assert_eq!(customized.gains_to_write(&BASS_SLAM), BASS_SLAM);
        assert_eq!(customized.slot_name(3), "Movies");
        assert_eq!(customized.slot_desired_gains(3), None);
        assert_eq!(customized.slot_color(3), [10, 200, 30]);
        assert!(customized.lock_active_profile);
        assert!(!customized.with_depop);
        assert_eq!(customized.prompt_mode, PromptSoundMode::Voice);
        assert_eq!(customized.chat_mix.game_focus, -5);
        assert_eq!(customized.chat_mix.chat_focus, 2);
        assert_eq!(customized.custom_presets.len(), 1);
        assert_eq!(customized.custom_presets[0].name, "My V");
        assert!(customized.lighting.stealth_mode);
        assert_eq!(customized.lighting.brightness, 70);
    }

    // ---- WP-E: Station alerts and defaults ----

    #[test]
    fn fresh_configs_turn_on_the_key_alerts_and_older_files_keep_theirs() {
        let fresh = Config::default();
        let ind = fresh.lighting.indicators;
        assert!(ind.mic_mute && ind.low_battery && ind.rf_disconnect);
        assert!(ind.volume, "volume feedback with the lights on stays on");
        assert!(!ind.sidetone && !ind.chat_mix && !ind.profile_switch && !ind.charging_complete);
        assert!(!fresh.lighting.volume_display);
        assert_eq!(ind.mic_mute_key_choice(), StatusKeyChoice::Auto);
        assert_eq!(ind.sidetone_key_choice(), StatusKeyChoice::Auto);
        let saved = toml::to_string_pretty(&fresh).unwrap();
        assert_eq!(Config::from_toml_str(&saved).unwrap().lighting, fresh.lighting);

        // Files saved before the alerts, or before lighting, existed light nothing new.
        let gains = "preset_name = \"Flat\"\ngains_db = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\n";
        for text in [gains.to_owned(), format!("{gains}[lighting]\nbrightness = 60\n")] {
            let ind = Config::from_toml_str(&text).unwrap().lighting.indicators;
            assert!(!ind.mic_mute && !ind.low_battery && !ind.rf_disconnect, "{text}");
        }
        // A 1.1.0 file keeps every switch as it was saved.
        let v110 = Config::from_toml_str(V1_1_0_FRESH).unwrap().lighting.indicators;
        assert!(!v110.mic_mute && !v110.low_battery && !v110.rf_disconnect);
    }

    #[test]
    fn the_first_switch_into_stealth_with_every_alert_off_turns_on_the_recommended_set_once() {
        let all_off = |l: &StationLightingConfig| {
            let i = l.indicators;
            !l.volume_display && !i.mic_mute && !i.low_battery && !i.rf_disconnect
        };
        // A 1.1.0 user with the lights on and every alert off.
        let mut lights = Config::from_toml_str(V1_1_0_FRESH).unwrap().lighting;
        assert!(lights.enter_stealth_mode());
        assert_eq!(lights.mode(), StationLightingMode::Stealth);
        let ind = lights.indicators;
        assert!(lights.volume_display && ind.mic_mute && ind.low_battery && ind.rf_disconnect);
        assert!(!ind.sidetone && !ind.chat_mix && !ind.profile_switch && !ind.charging_complete);

        // The user turns them off again: later switches, also after a restart, leave them off.
        lights.volume_display = false;
        lights.indicators.mic_mute = false;
        lights.indicators.low_battery = false;
        lights.indicators.rf_disconnect = false;
        lights.set_normal_mode();
        let cfg = Config {
            lighting: lights,
            ..Config::default()
        };
        let mut lights = Config::from_toml_str(&toml::to_string_pretty(&cfg).unwrap())
            .unwrap()
            .lighting;
        assert!(!lights.enter_stealth_mode());
        assert_eq!(lights.mode(), StationLightingMode::Stealth);
        assert!(all_off(&lights));

        // Picking Stealth while already in it is no switch; leaving and coming back is.
        let mut already = Config::from_toml_str(V1_1_0_CUSTOMIZED).unwrap().lighting;
        assert_eq!(already.mode(), StationLightingMode::Stealth);
        assert!(!already.enter_stealth_mode());
        assert!(all_off(&already));
        already.set_all_off_mode();
        assert!(already.enter_stealth_mode());
        assert!(already.indicators.mic_mute);

        // A first switch with an alert already on keeps the user's choice, and was the one switch.
        let mut chosen = Config::from_toml_str(V1_1_0_FRESH).unwrap().lighting;
        chosen.indicators.charging_complete = true;
        assert!(!chosen.enter_stealth_mode());
        assert!(all_off(&chosen));
        chosen.indicators.charging_complete = false;
        chosen.set_normal_mode();
        assert!(!chosen.enter_stealth_mode());
        assert!(all_off(&chosen));
    }

    #[test]
    fn a_stored_1_1_0_default_status_key_reads_as_automatic_until_the_user_picks_one() {
        let v110 = Config::from_toml_str(V1_1_0_FRESH).unwrap().lighting.indicators;
        assert_eq!(v110.mic_mute_key_choice(), StatusKeyChoice::LegacyDefault(4));
        assert_eq!(v110.sidetone_key_choice(), StatusKeyChoice::LegacyDefault(3));

        // Another key in a 1.1.0 file was the user's pick and stays fixed.
        let other = V1_1_0_FRESH.replace("mic_mute_key = 4", "mic_mute_key = 2");
        let other = Config::from_toml_str(&other).unwrap().lighting.indicators;
        assert_eq!(other.mic_mute_key_choice(), StatusKeyChoice::Key(2));

        // Picking a key, 1.1.0's default included, is a choice that survives saving.
        let mut cfg = Config::default();
        cfg.lighting.indicators = v110;
        cfg.lighting.indicators.choose_mic_mute_key(4);
        cfg.lighting.indicators.choose_sidetone_key(AUTO_STATUS_KEY);
        let reloaded = Config::from_toml_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        let ind = reloaded.lighting.indicators;
        assert_eq!(ind.mic_mute_key_choice(), StatusKeyChoice::Key(4));
        assert_eq!(ind.sidetone_key_choice(), StatusKeyChoice::Auto);

        // Loading and saving a 1.1.0 file does not turn its stored keys into choices.
        let resaved = toml::to_string_pretty(&Config::from_toml_str(V1_1_0_FRESH).unwrap()).unwrap();
        let again = Config::from_toml_str(&resaved).unwrap().lighting.indicators;
        assert_eq!(again.mic_mute_key_choice(), StatusKeyChoice::LegacyDefault(4));
        assert_eq!(again.sidetone_key_choice(), StatusKeyChoice::LegacyDefault(3));
    }

    // ---- WP-F: Battery and tray ----

    #[test]
    fn the_low_battery_notification_is_on_for_fresh_and_1_1_0_configs_and_a_switch_off_sticks() {
        assert!(Config::default().low_battery_notification);
        for text in [V1_1_0_FRESH, V1_1_0_CUSTOMIZED] {
            assert!(!text.contains("low_battery_notification"));
            assert!(Config::from_toml_str(text).unwrap().low_battery_notification);
        }
        let off = Config {
            low_battery_notification: false,
            ..Config::default()
        };
        let saved = toml::to_string_pretty(&off).unwrap();
        assert!(saved.contains("low_battery_notification = false"));
        assert!(!Config::from_toml_str(&saved).unwrap().low_battery_notification);
    }

    // ---- WP-G: Preset sharing ----

    const BALANCED: [f32; 10] = [2.8, 2.2, 0.5, -1.2, -0.4, 0.2, 1.4, 2.2, 1.0, -0.5];

    #[test]
    fn a_config_still_naming_harman_reference_names_balanced_and_is_not_edited() {
        // 1.1.0 with "Harman Reference" active in slot 2.
        let mut cfg = Config::from_toml_str(V1_1_0_CUSTOMIZED).unwrap();
        assert_eq!(cfg.preset_name, "Balanced");
        assert_eq!(cfg.slot_name(2), "Balanced");
        assert_eq!(cfg.gains_db, BALANCED);
        assert!(!cfg.is_current_preset_modified());
        // Leaving the slot and coming back keeps the new name.
        cfg.select_active_slot(1, None);
        cfg.select_active_slot(2, None);
        assert_eq!(cfg.preset_name, "Balanced");
        assert!(!cfg.is_current_preset_modified());
        // An edit made to it is an edit of Balanced.
        cfg.gains_db[0] = 3.5;
        assert!(cfg.is_current_preset_modified());

        // A single-slot config from before the slots, in any letter case.
        let legacy = "preset_name = \"harman reference\"\n\
                      gains_db = [2.8, 2.2, 0.5, -1.2, -0.4, 0.2, 1.4, 2.2, 1.0, -0.5]\n";
        let cfg = Config::from_toml_str(legacy).unwrap();
        assert_eq!(cfg.preset_name, "Balanced");
        assert_eq!(cfg.slot_name(1), "Balanced");
        assert!(!cfg.is_current_preset_modified());

        // A preset the user saved under the old name, or under the new one, stays theirs.
        for own in ["Harman Reference", "Balanced"] {
            let text = format!(
                "{legacy}[[custom_presets]]\nname = \"{own}\"\n\
                 gains_db = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\n"
            );
            let cfg = Config::from_toml_str(&text).unwrap();
            assert_eq!(cfg.preset_name, "harman reference", "{own}");
            assert_eq!(cfg.custom_presets[0].name, own);
        }
    }

    /// `src/testdata/ngenuity-preferences.json`, Base64 as NGENUITY writes it: profile "Default"
    /// with Footsteps+, Movie Night, a 5-band preset and an unnamed one; profile "Gaming" with a
    /// second "movie night" and Flat Out; a profile without device storages.
    fn ngenuity_fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/ngenuity-preferences.json")
    }

    #[test]
    fn ngenuity_lists_each_importable_preset_once_from_its_preferences_file() {
        let fixture = ngenuity_fixture();
        assert_eq!(
            ngenuity_preset_names(&fixture).unwrap(),
            ["Footsteps+", "Movie Night", "Flat Out"]
        );
        // A listed name imports the first preset of that name, as the daemon does.
        assert_eq!(
            import_preset_from_ngenuity(&fixture, "Movie Night").unwrap(),
            [5.04, 4.01, 2.46, 0.93, -0.58, -1.05, 0.27, 1.64, 2.32, 1.88]
        );
        // The skipped ones cannot be imported either.
        let err = import_preset_from_ngenuity(&fixture, "Five Band").unwrap_err();
        assert!(err.contains("5 bands"), "{err}");

        // Not installed, or not NGENUITY's format: an error to show, never a panic.
        assert!(ngenuity_preset_names(&fixture.with_file_name("missing.json")).is_err());
        let dir = std::env::temp_dir().join(format!("hyperx-eq-ngenuity-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for (text, error) in [("e30=", "Missing `_profiles`"), ("not base64!", "Invalid base64")] {
            let path = dir.join("preferences.json");
            fs::write(&path, text).unwrap();
            let err = ngenuity_preset_names(&path).unwrap_err();
            assert!(err.contains(error), "{text}: {err}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // ---- WP-I: Per-game slots ----

    #[test]
    fn per_game_slots_are_off_for_fresh_and_1_1_0_configs_and_their_rules_survive_a_round_trip() {
        assert_eq!(Config::default().auto_slots, AutoSlotsConfig::default());
        assert!(!Config::default().auto_slots.enabled);
        for text in [V1_1_0_FRESH, V1_1_0_CUSTOMIZED] {
            assert!(!text.contains("auto_slots"));
            let cfg = Config::from_toml_str(text).unwrap();
            assert!(!cfg.auto_slots.enabled && cfg.auto_slots.rules.is_empty());
        }

        let mut cfg = Config::from_toml_str(V1_1_0_CUSTOMIZED).unwrap();
        cfg.auto_slots.enabled = true;
        cfg.auto_slots.add("game.exe", 2);
        cfg.auto_slots.add("Racer.exe", 3);
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert!(saved.contains("[auto_slots]") && saved.contains("Racer.exe"), "{saved}");
        let reloaded = Config::from_toml_str(&saved).unwrap();
        assert_eq!(reloaded, cfg);
        assert_eq!(reloaded.auto_slots.slot_for("RACER.EXE"), Some(3));

        // A section written by hand: only the rules, the switch stays off.
        let typed = format!("{V1_1_0_FRESH}\n[[auto_slots.rules]]\nexe = \"game.exe\"\nslot = 2\n");
        let typed = Config::from_toml_str(&typed).unwrap();
        assert!(!typed.auto_slots.enabled);
        assert_eq!(typed.auto_slots.slot_for("game.exe"), Some(2));
    }

    // ---- Coordinator: tests stay away from the real settings ----

    #[test]
    fn tests_never_read_or_write_the_real_settings_or_backups() {
        let temp = std::env::temp_dir();
        for path in [Config::config_dir(), Config::config_path(), Config::backup_dir()] {
            assert!(path.starts_with(&temp), "{} is outside the temp folder", path.display());
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            assert!(!Config::config_path().starts_with(PathBuf::from(appdata)));
        }
    }
}

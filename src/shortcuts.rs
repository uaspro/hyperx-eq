//! Optional configurable PC global keyboard shortcuts.
//!
//! Global shortcuts start disabled by default, require the HyperX EQ background tray daemon,
//! handle duplicate conflicts and OS registration collisions explicitly, suppress key repeats
//! (`MOD_NOREPEAT` + cooldown guard), unregister cleanly on edit/disable/quit, and route every
//! change through the same verified daemon handlers as the UI.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GetLastError, HWND};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};

/// Minimum interval between repeated executions of the same shortcut action.
pub const SHORTCUT_REPEAT_COOLDOWN: Duration = Duration::from_millis(150);

/// Base Win32 `RegisterHotKey` ID (strictly within the user range `0x0000..=0xBFFF`).
const HOTKEY_ID_BASE: i32 = 0x1500;

/// Supported actions for configurable PC global shortcuts.
///
/// Every action routes through an already-verified daemon path and never triggers automatically
/// on startup or reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ShortcutAction {
    ChatMixTowardGame,
    ChatMixTowardChat,
    ChatMixCenter,
    TogglePlaybackMute,
    MuteMicrophone,
    UnmuteMicrophone,
    ToggleMicrophoneMute,
    ToggleSidetone,
    SelectSlot1,
    SelectSlot2,
    SelectSlot3,
    ShowBatteryOnStation,
}

/// Canonical display and registration order for all supported global shortcut actions.
pub const ALL_SHORTCUT_ACTIONS: [ShortcutAction; 12] = [
    ShortcutAction::ChatMixTowardGame,
    ShortcutAction::ChatMixTowardChat,
    ShortcutAction::ChatMixCenter,
    ShortcutAction::TogglePlaybackMute,
    ShortcutAction::MuteMicrophone,
    ShortcutAction::UnmuteMicrophone,
    ShortcutAction::ToggleMicrophoneMute,
    ShortcutAction::ToggleSidetone,
    ShortcutAction::SelectSlot1,
    ShortcutAction::SelectSlot2,
    ShortcutAction::SelectSlot3,
    ShortcutAction::ShowBatteryOnStation,
];

impl ShortcutAction {
    pub fn ordinal(self) -> usize {
        match self {
            Self::ChatMixTowardGame => 0,
            Self::ChatMixTowardChat => 1,
            Self::ChatMixCenter => 2,
            Self::TogglePlaybackMute => 3,
            Self::MuteMicrophone => 4,
            Self::UnmuteMicrophone => 5,
            Self::ToggleMicrophoneMute => 6,
            Self::ToggleSidetone => 7,
            Self::SelectSlot1 => 8,
            Self::SelectSlot2 => 9,
            Self::SelectSlot3 => 10,
            Self::ShowBatteryOnStation => 11,
        }
    }

    pub fn hotkey_id(self) -> i32 {
        HOTKEY_ID_BASE + self.ordinal() as i32
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ChatMixTowardGame => "Game/Chat: toward Game",
            Self::ChatMixTowardChat => "Game/Chat: toward Chat",
            Self::ChatMixCenter => "Game/Chat: Center (0)",
            Self::TogglePlaybackMute => "Toggle playback mute",
            Self::MuteMicrophone => "Mute microphone",
            Self::UnmuteMicrophone => "Unmute microphone",
            Self::ToggleMicrophoneMute => "Toggle microphone mute",
            Self::ToggleSidetone => "Toggle sidetone",
            Self::SelectSlot1 => "Select EQ Slot 1",
            Self::SelectSlot2 => "Select EQ Slot 2",
            Self::SelectSlot3 => "Select EQ Slot 3",
            Self::ShowBatteryOnStation => "Show battery on station",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            Self::ChatMixTowardGame
            | Self::ChatMixTowardChat
            | Self::ChatMixCenter
            | Self::TogglePlaybackMute => "Audio & Mix",
            Self::MuteMicrophone
            | Self::UnmuteMicrophone
            | Self::ToggleMicrophoneMute
            | Self::ToggleSidetone => "Microphone",
            Self::SelectSlot1
            | Self::SelectSlot2
            | Self::SelectSlot3
            | Self::ShowBatteryOnStation => "Profiles & Station",
        }
    }
}

/// Modifier flags for a global keyboard shortcut.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShortcutModifiers {
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub win: bool,
}

impl ShortcutModifiers {
    pub const fn new(ctrl: bool, alt: bool, shift: bool, win: bool) -> Self {
        Self {
            ctrl,
            alt,
            shift,
            win,
        }
    }

    pub const fn has_non_shift(self) -> bool {
        self.ctrl || self.alt || self.win
    }

    /// Encode modifier flags for Win32 `RegisterHotKey`, always including `MOD_NOREPEAT`.
    pub const fn to_win32_flags(self) -> u32 {
        let mut flags = MOD_NOREPEAT;
        if self.ctrl {
            flags |= MOD_CONTROL;
        }
        if self.alt {
            flags |= MOD_ALT;
        }
        if self.shift {
            flags |= MOD_SHIFT;
        }
        if self.win {
            flags |= MOD_WIN;
        }
        flags
    }
}

/// Supported non-media virtual keys for PC global shortcuts.
///
/// Media/volume keys (`VK_MEDIA_*`, `VK_VOLUME_*`) are deliberately excluded so global
/// shortcuts never hijack unrelated keyboards or conflict with the headset's native controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShortcutKey {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    Minus,
    Equals,
    OpenBracket,
    CloseBracket,
}

impl ShortcutKey {
    pub const fn vk_code(self) -> u32 {
        match self {
            Self::A => 0x41,
            Self::B => 0x42,
            Self::C => 0x43,
            Self::D => 0x44,
            Self::E => 0x45,
            Self::F => 0x46,
            Self::G => 0x47,
            Self::H => 0x48,
            Self::I => 0x49,
            Self::J => 0x4A,
            Self::K => 0x4B,
            Self::L => 0x4C,
            Self::M => 0x4D,
            Self::N => 0x4E,
            Self::O => 0x4F,
            Self::P => 0x50,
            Self::Q => 0x51,
            Self::R => 0x52,
            Self::S => 0x53,
            Self::T => 0x54,
            Self::U => 0x55,
            Self::V => 0x56,
            Self::W => 0x57,
            Self::X => 0x58,
            Self::Y => 0x59,
            Self::Z => 0x5A,
            Self::Num0 => 0x30,
            Self::Num1 => 0x31,
            Self::Num2 => 0x32,
            Self::Num3 => 0x33,
            Self::Num4 => 0x34,
            Self::Num5 => 0x35,
            Self::Num6 => 0x36,
            Self::Num7 => 0x37,
            Self::Num8 => 0x38,
            Self::Num9 => 0x39,
            Self::F1 => 0x70,
            Self::F2 => 0x71,
            Self::F3 => 0x72,
            Self::F4 => 0x73,
            Self::F5 => 0x74,
            Self::F6 => 0x75,
            Self::F7 => 0x76,
            Self::F8 => 0x77,
            Self::F9 => 0x78,
            Self::F10 => 0x79,
            Self::F11 => 0x7A,
            Self::F12 => 0x7B,
            Self::F13 => 0x7C,
            Self::F14 => 0x7D,
            Self::F15 => 0x7E,
            Self::F16 => 0x7F,
            Self::F17 => 0x80,
            Self::F18 => 0x81,
            Self::F19 => 0x82,
            Self::F20 => 0x83,
            Self::F21 => 0x84,
            Self::F22 => 0x85,
            Self::F23 => 0x86,
            Self::F24 => 0x87,
            Self::ArrowUp => 0x26,
            Self::ArrowDown => 0x28,
            Self::ArrowLeft => 0x25,
            Self::ArrowRight => 0x27,
            Self::Home => 0x24,
            Self::End => 0x23,
            Self::PageUp => 0x21,
            Self::PageDown => 0x22,
            Self::Insert => 0x2D,
            Self::Delete => 0x2E,
            Self::Minus => 0xBD,
            Self::Equals => 0xBB,
            Self::OpenBracket => 0xDB,
            Self::CloseBracket => 0xDD,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
            Self::G => "G",
            Self::H => "H",
            Self::I => "I",
            Self::J => "J",
            Self::K => "K",
            Self::L => "L",
            Self::M => "M",
            Self::N => "N",
            Self::O => "O",
            Self::P => "P",
            Self::Q => "Q",
            Self::R => "R",
            Self::S => "S",
            Self::T => "T",
            Self::U => "U",
            Self::V => "V",
            Self::W => "W",
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
            Self::Num0 => "0",
            Self::Num1 => "1",
            Self::Num2 => "2",
            Self::Num3 => "3",
            Self::Num4 => "4",
            Self::Num5 => "5",
            Self::Num6 => "6",
            Self::Num7 => "7",
            Self::Num8 => "8",
            Self::Num9 => "9",
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
            Self::F13 => "F13",
            Self::F14 => "F14",
            Self::F15 => "F15",
            Self::F16 => "F16",
            Self::F17 => "F17",
            Self::F18 => "F18",
            Self::F19 => "F19",
            Self::F20 => "F20",
            Self::F21 => "F21",
            Self::F22 => "F22",
            Self::F23 => "F23",
            Self::F24 => "F24",
            Self::ArrowUp => "Up",
            Self::ArrowDown => "Down",
            Self::ArrowLeft => "Left",
            Self::ArrowRight => "Right",
            Self::Home => "Home",
            Self::End => "End",
            Self::PageUp => "PgUp",
            Self::PageDown => "PgDn",
            Self::Insert => "Ins",
            Self::Delete => "Del",
            Self::Minus => "-",
            Self::Equals => "=",
            Self::OpenBracket => "[",
            Self::CloseBracket => "]",
        }
    }

    pub const fn allows_without_modifier(self) -> bool {
        matches!(
            self,
            Self::F13
                | Self::F14
                | Self::F15
                | Self::F16
                | Self::F17
                | Self::F18
                | Self::F19
                | Self::F20
                | Self::F21
                | Self::F22
                | Self::F23
                | Self::F24
        )
    }
}

/// Complete key combination for a global shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShortcutCombo {
    #[serde(default)]
    pub modifiers: ShortcutModifiers,
    pub key: ShortcutKey,
}

impl ShortcutCombo {
    pub const fn new(modifiers: ShortcutModifiers, key: ShortcutKey) -> Self {
        Self { modifiers, key }
    }

    /// Reject unsafe or OS-reserved key combinations that would disrupt normal desktop typing.
    pub fn validate(&self) -> Result<(), &'static str> {
        let m = self.modifiers;
        if !m.has_non_shift() && !self.key.allows_without_modifier() {
            return Err("Add Ctrl, Alt, or Win (only F13–F24 work without a modifier).");
        }
        if m.alt && !m.ctrl && !m.shift && !m.win && self.key == ShortcutKey::F4 {
            return Err("Alt+F4 is reserved for closing windows.");
        }
        if m.ctrl && m.alt && !m.win && self.key == ShortcutKey::Delete {
            return Err("Ctrl+Alt+Delete is reserved by Windows.");
        }
        if m.win && !m.ctrl && !m.alt && !m.shift && self.key == ShortcutKey::L {
            return Err("Win+L is reserved for locking Windows.");
        }
        Ok(())
    }

    pub fn display(&self) -> String {
        let mut parts: Vec<&'static str> = Vec::with_capacity(5);
        if self.modifiers.ctrl {
            parts.push("Ctrl");
        }
        if self.modifiers.alt {
            parts.push("Alt");
        }
        if self.modifiers.shift {
            parts.push("Shift");
        }
        if self.modifiers.win {
            parts.push("Win");
        }
        parts.push(self.key.label());
        parts.join("+")
    }
}

/// Persisted shortcut assignment for a single action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutBinding {
    pub action: ShortcutAction,
    #[serde(default)]
    pub enabled: bool,
    pub combo: ShortcutCombo,
}

/// Persisted global shortcut preferences in `config.toml`.
///
/// Starts completely disabled (`enabled = false`, no bindings) on fresh installs and upgrades.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalShortcutsConfig {
    /// Master switch for PC global keyboard shortcuts. Defaults to `false`.
    #[serde(default)]
    pub enabled: bool,
    /// Per-action shortcut bindings. Empty by default.
    #[serde(default)]
    pub bindings: Vec<ShortcutBinding>,
}

impl GlobalShortcutsConfig {
    pub fn binding_for(&self, action: ShortcutAction) -> Option<&ShortcutBinding> {
        self.bindings.iter().find(|b| b.action == action)
    }

    pub fn set_binding(&mut self, action: ShortcutAction, combo: ShortcutCombo, enabled: bool) {
        if let Some(existing) = self.bindings.iter_mut().find(|b| b.action == action) {
            existing.combo = combo;
            existing.enabled = enabled;
        } else {
            self.bindings.push(ShortcutBinding {
                action,
                enabled,
                combo,
            });
            self.bindings.sort_by_key(|b| b.action.ordinal());
        }
    }

    pub fn set_action_enabled(&mut self, action: ShortcutAction, enabled: bool) {
        if let Some(existing) = self.bindings.iter_mut().find(|b| b.action == action) {
            existing.enabled = enabled;
        }
    }

    pub fn clear_binding(&mut self, action: ShortcutAction) {
        self.bindings.retain(|b| b.action != action);
    }

    pub fn clear_all(&mut self) {
        self.bindings.clear();
    }

    /// Deduplicate any repeated action entries from hand-edited configs and sort canonically.
    pub fn sanitized(self) -> Self {
        let mut seen = [false; ALL_SHORTCUT_ACTIONS.len()];
        let mut out = Vec::with_capacity(self.bindings.len());
        for binding in self.bindings {
            let idx = binding.action.ordinal();
            if !seen[idx] {
                seen[idx] = true;
                out.push(binding);
            }
        }
        out.sort_by_key(|b| b.action.ordinal());
        Self {
            enabled: self.enabled,
            bindings: out,
        }
    }

    /// Find any other enabled binding using the same key combination.
    pub fn duplicate_conflict_for(&self, action: ShortcutAction) -> Option<ShortcutAction> {
        if !self.enabled {
            return None;
        }
        let target = self.binding_for(action)?;
        if !target.enabled {
            return None;
        }
        self.bindings
            .iter()
            .find(|b| b.action != action && b.enabled && b.combo == target.combo)
            .map(|b| b.action)
    }
}

/// Live registration outcome for one shortcut action, published by the tray daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShortcutRegistrationState {
    Disabled,
    Registered,
    InvalidBinding { reason: String },
    DuplicateConflict { other_action: ShortcutAction },
    OsCollision { win32_error: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutStatusEntry {
    pub action: ShortcutAction,
    pub state: ShortcutRegistrationState,
}

/// Snapshot of daemon global-shortcut registrations and most recent execution result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutsRuntimeState {
    #[serde(default)]
    pub entries: Vec<ShortcutStatusEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_feedback: Option<String>,
}

impl ShortcutsRuntimeState {
    pub fn status_for(&self, action: ShortcutAction) -> ShortcutRegistrationState {
        self.entries
            .iter()
            .find(|e| e.action == action)
            .map(|e| e.state.clone())
            .unwrap_or(ShortcutRegistrationState::Disabled)
    }

    pub fn active_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e.state, ShortcutRegistrationState::Registered))
            .count()
    }

    pub fn issue_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| {
                matches!(
                    e.state,
                    ShortcutRegistrationState::InvalidBinding { .. }
                        | ShortcutRegistrationState::DuplicateConflict { .. }
                        | ShortcutRegistrationState::OsCollision { .. }
                )
            })
            .count()
    }
}

/// Platform abstraction over Win32 `RegisterHotKey` / `UnregisterHotKey`.
pub trait HotkeyBackend {
    fn register(&mut self, id: i32, modifiers: u32, vk: u32) -> Result<(), u32>;
    fn unregister(&mut self, id: i32);
}

/// Live Win32 hotkey backend attached to the tray message-pump window.
pub struct Win32HotkeyBackend {
    hwnd: usize,
}

impl Win32HotkeyBackend {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: hwnd as usize,
        }
    }
}

impl HotkeyBackend for Win32HotkeyBackend {
    fn register(&mut self, id: i32, modifiers: u32, vk: u32) -> Result<(), u32> {
        let ok = unsafe { RegisterHotKey(self.hwnd as HWND, id, modifiers, vk) };
        if ok != 0 {
            Ok(())
        } else {
            Err(unsafe { GetLastError() })
        }
    }

    fn unregister(&mut self, id: i32) {
        unsafe {
            UnregisterHotKey(self.hwnd as HWND, id);
        }
    }
}

/// Manages OS hotkey registration, conflict rejection, repeat suppression, and cleanup on drop.
pub struct HotkeyManager<B: HotkeyBackend> {
    backend: B,
    registered: BTreeMap<i32, (ShortcutAction, ShortcutCombo)>,
    last_triggered: BTreeMap<ShortcutAction, Instant>,
    cooldown: Duration,
}

impl<B: HotkeyBackend> HotkeyManager<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            registered: BTreeMap::new(),
            last_triggered: BTreeMap::new(),
            cooldown: SHORTCUT_REPEAT_COOLDOWN,
        }
    }

    #[cfg(test)]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    #[cfg(test)]
    pub fn registered_count(&self) -> usize {
        self.registered.len()
    }

    /// Reconcile OS registrations against `cfg`. Always unregisters stale bindings first so
    /// swapping keys between two actions succeeds without false self-collisions.
    pub fn sync(&mut self, cfg: &GlobalShortcutsConfig) -> ShortcutsRuntimeState {
        let sanitized = cfg.clone().sanitized();
        self.unregister_all();

        let mut entries = Vec::with_capacity(ALL_SHORTCUT_ACTIONS.len());
        if !sanitized.enabled {
            for action in ALL_SHORTCUT_ACTIONS {
                entries.push(ShortcutStatusEntry {
                    action,
                    state: ShortcutRegistrationState::Disabled,
                });
            }
            return ShortcutsRuntimeState {
                entries,
                last_feedback: None,
            };
        }

        // First validate all enabled bindings and index their combos to catch internal duplicates.
        let mut by_combo: HashMap<ShortcutCombo, Vec<ShortcutAction>> = HashMap::new();
        let mut validation_errors: HashMap<ShortcutAction, &'static str> = HashMap::new();
        for binding in &sanitized.bindings {
            if !binding.enabled {
                continue;
            }
            match binding.combo.validate() {
                Ok(()) => {
                    by_combo
                        .entry(binding.combo)
                        .or_default()
                        .push(binding.action);
                }
                Err(reason) => {
                    validation_errors.insert(binding.action, reason);
                }
            }
        }

        for action in ALL_SHORTCUT_ACTIONS {
            let Some(binding) = sanitized.binding_for(action).filter(|b| b.enabled) else {
                entries.push(ShortcutStatusEntry {
                    action,
                    state: ShortcutRegistrationState::Disabled,
                });
                continue;
            };
            if let Some(reason) = validation_errors.get(&action) {
                entries.push(ShortcutStatusEntry {
                    action,
                    state: ShortcutRegistrationState::InvalidBinding {
                        reason: (*reason).to_owned(),
                    },
                });
                continue;
            }
            if let Some(actions) = by_combo.get(&binding.combo)
                && actions.len() > 1
            {
                let other = actions
                    .iter()
                    .copied()
                    .find(|&a| a != action)
                    .unwrap_or(action);
                entries.push(ShortcutStatusEntry {
                    action,
                    state: ShortcutRegistrationState::DuplicateConflict {
                        other_action: other,
                    },
                });
                continue;
            }

            let id = action.hotkey_id();
            let mods = binding.combo.modifiers.to_win32_flags();
            let vk = binding.combo.key.vk_code();
            let state = match self.backend.register(id, mods, vk) {
                Ok(()) => {
                    self.registered.insert(id, (action, binding.combo));
                    ShortcutRegistrationState::Registered
                }
                Err(win32_error) => ShortcutRegistrationState::OsCollision { win32_error },
            };
            entries.push(ShortcutStatusEntry { action, state });
        }

        ShortcutsRuntimeState {
            entries,
            last_feedback: None,
        }
    }

    /// Translate an incoming `WM_HOTKEY` identifier into an action while suppressing key repeats.
    pub fn handle_hotkey(&mut self, hotkey_id: i32, now: Instant) -> Option<ShortcutAction> {
        let &(action, _) = self.registered.get(&hotkey_id)?;
        if let Some(&prev) = self.last_triggered.get(&action)
            && now.saturating_duration_since(prev) < self.cooldown
        {
            return None;
        }
        self.last_triggered.insert(action, now);
        Some(action)
    }

    /// Unregister every active hotkey and clear repeat state.
    pub fn unregister_all(&mut self) {
        let ids: Vec<i32> = self.registered.keys().copied().collect();
        for id in ids {
            self.backend.unregister(id);
        }
        self.registered.clear();
        self.last_triggered.clear();
    }
}

impl<B: HotkeyBackend> Drop for HotkeyManager<B> {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[derive(Default)]
    struct FakeHotkeyBackend {
        active: BTreeMap<i32, (u32, u32)>,
        os_occupied: HashSet<(u32, u32)>,
        register_calls: usize,
        unregister_calls: usize,
    }

    impl HotkeyBackend for FakeHotkeyBackend {
        fn register(&mut self, id: i32, modifiers: u32, vk: u32) -> Result<(), u32> {
            self.register_calls += 1;
            let key = (modifiers & !MOD_NOREPEAT, vk);
            if self.os_occupied.contains(&key)
                || self
                    .active
                    .values()
                    .any(|&(m, v)| (m & !MOD_NOREPEAT, v) == key)
            {
                return Err(1409); // ERROR_HOTKEY_ALREADY_REGISTERED
            }
            self.active.insert(id, (modifiers, vk));
            Ok(())
        }

        fn unregister(&mut self, id: i32) {
            self.unregister_calls += 1;
            self.active.remove(&id);
        }
    }

    fn ctrl_alt(key: ShortcutKey) -> ShortcutCombo {
        ShortcutCombo::new(ShortcutModifiers::new(true, true, false, false), key)
    }

    #[test]
    fn shortcuts_start_disabled_and_register_nothing_until_opted_in() {
        let cfg = GlobalShortcutsConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.bindings.is_empty());

        let mut mgr = HotkeyManager::new(FakeHotkeyBackend::default());
        let status = mgr.sync(&cfg);
        assert_eq!(status.active_count(), 0);
        assert_eq!(mgr.registered_count(), 0);
        assert_eq!(mgr.backend().register_calls, 0);
    }

    #[test]
    fn validation_rejects_bare_typing_keys_and_reserved_os_combos_while_allowing_f13_and_modified() {
        assert!(ShortcutCombo::new(ShortcutModifiers::default(), ShortcutKey::M).validate().is_err());
        assert!(
            ShortcutCombo::new(ShortcutModifiers::new(false, false, true, false), ShortcutKey::M)
                .validate()
                .is_err()
        );
        assert!(
            ShortcutCombo::new(ShortcutModifiers::new(false, true, false, false), ShortcutKey::F4)
                .validate()
                .is_err()
        );
        assert!(
            ShortcutCombo::new(ShortcutModifiers::new(true, true, false, false), ShortcutKey::Delete)
                .validate()
                .is_err()
        );
        assert!(
            ShortcutCombo::new(ShortcutModifiers::new(false, false, false, true), ShortcutKey::L)
                .validate()
                .is_err()
        );

        assert!(ctrl_alt(ShortcutKey::M).validate().is_ok());
        assert!(
            ShortcutCombo::new(ShortcutModifiers::default(), ShortcutKey::F13)
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn duplicate_conflicts_and_os_collisions_prevent_double_actions_and_report_precisely() {
        let mut backend = FakeHotkeyBackend::default();
        let occupied = ctrl_alt(ShortcutKey::C);
        backend
            .os_occupied
            .insert((occupied.modifiers.to_win32_flags() & !MOD_NOREPEAT, occupied.key.vk_code()));

        let mut cfg = GlobalShortcutsConfig {
            enabled: true,
            bindings: Vec::new(),
        };
        // Duplicate combo shared by MuteMicrophone and TogglePlaybackMute: neither may register!
        cfg.set_binding(ShortcutAction::MuteMicrophone, ctrl_alt(ShortcutKey::M), true);
        cfg.set_binding(
            ShortcutAction::TogglePlaybackMute,
            ctrl_alt(ShortcutKey::M),
            true,
        );
        // OS collision on ChatMixCenter: reported explicitly.
        cfg.set_binding(ShortcutAction::ChatMixCenter, occupied, true);
        // Distinct valid combo on UnmuteMicrophone: registers cleanly with MOD_NOREPEAT.
        cfg.set_binding(ShortcutAction::UnmuteMicrophone, ctrl_alt(ShortcutKey::U), true);
        // Disabled binding on ToggleSidetone: ignored cleanly.
        cfg.set_binding(ShortcutAction::ToggleSidetone, ctrl_alt(ShortcutKey::S), false);

        let mut mgr = HotkeyManager::new(backend);
        let status = mgr.sync(&cfg);

        assert_eq!(status.active_count(), 1);
        assert_eq!(status.issue_count(), 3);
        assert_eq!(
            status.status_for(ShortcutAction::MuteMicrophone),
            ShortcutRegistrationState::DuplicateConflict {
                other_action: ShortcutAction::TogglePlaybackMute,
            }
        );
        assert_eq!(
            status.status_for(ShortcutAction::TogglePlaybackMute),
            ShortcutRegistrationState::DuplicateConflict {
                other_action: ShortcutAction::MuteMicrophone,
            }
        );
        assert_eq!(
            status.status_for(ShortcutAction::ChatMixCenter),
            ShortcutRegistrationState::OsCollision { win32_error: 1409 }
        );
        assert_eq!(
            status.status_for(ShortcutAction::UnmuteMicrophone),
            ShortcutRegistrationState::Registered
        );
        assert_eq!(
            status.status_for(ShortcutAction::ToggleSidetone),
            ShortcutRegistrationState::Disabled
        );

        // Verify MOD_NOREPEAT is always passed to Win32 RegisterHotKey.
        let id = ShortcutAction::UnmuteMicrophone.hotkey_id();
        let (mods, vk) = mgr.backend().active[&id];
        assert_ne!(mods & MOD_NOREPEAT, 0);
        assert_eq!(vk, ShortcutKey::U.vk_code());
    }

    #[test]
    fn repeat_suppression_prevents_double_trigger_and_cleanup_unregisters_on_disable_and_quit() {
        let mut cfg = GlobalShortcutsConfig {
            enabled: true,
            bindings: Vec::new(),
        };
        cfg.set_binding(
            ShortcutAction::ChatMixTowardGame,
            ctrl_alt(ShortcutKey::ArrowLeft),
            true,
        );
        cfg.set_binding(
            ShortcutAction::ChatMixTowardChat,
            ctrl_alt(ShortcutKey::ArrowRight),
            true,
        );

        let mut mgr = HotkeyManager::new(FakeHotkeyBackend::default());
        let status = mgr.sync(&cfg);
        assert_eq!(status.active_count(), 2);

        let t0 = Instant::now();
        let left_id = ShortcutAction::ChatMixTowardGame.hotkey_id();
        let right_id = ShortcutAction::ChatMixTowardChat.hotkey_id();

        // First trigger fires; rapid repeat within 150 ms is suppressed; distinct action still fires.
        assert_eq!(
            mgr.handle_hotkey(left_id, t0),
            Some(ShortcutAction::ChatMixTowardGame)
        );
        assert_eq!(
            mgr.handle_hotkey(left_id, t0 + Duration::from_millis(50)),
            None
        );
        assert_eq!(
            mgr.handle_hotkey(right_id, t0 + Duration::from_millis(50)),
            Some(ShortcutAction::ChatMixTowardChat)
        );
        assert_eq!(
            mgr.handle_hotkey(left_id, t0 + SHORTCUT_REPEAT_COOLDOWN),
            Some(ShortcutAction::ChatMixTowardGame)
        );

        // Disabling unregisters all active hotkeys cleanly.
        cfg.enabled = false;
        let disabled = mgr.sync(&cfg);
        assert_eq!(disabled.active_count(), 0);
        assert!(mgr.backend().active.is_empty());
        assert_eq!(mgr.backend().unregister_calls, 2);

        // Re-enable and verify Drop / quit cleans up all registered IDs.
        cfg.enabled = true;
        mgr.sync(&cfg);
        assert_eq!(mgr.backend().active.len(), 2);
        mgr.unregister_all();
        assert!(mgr.backend().active.is_empty());
        assert_eq!(mgr.backend().unregister_calls, 4);
    }

    #[test]
    fn swapping_two_shortcuts_in_one_sync_succeeds_without_self_collision() {
        let mut cfg = GlobalShortcutsConfig {
            enabled: true,
            bindings: Vec::new(),
        };
        cfg.set_binding(ShortcutAction::SelectSlot1, ctrl_alt(ShortcutKey::Num1), true);
        cfg.set_binding(ShortcutAction::SelectSlot2, ctrl_alt(ShortcutKey::Num2), true);

        let mut mgr = HotkeyManager::new(FakeHotkeyBackend::default());
        assert_eq!(mgr.sync(&cfg).active_count(), 2);

        // Swap combos between Slot 1 and Slot 2.
        cfg.set_binding(ShortcutAction::SelectSlot1, ctrl_alt(ShortcutKey::Num2), true);
        cfg.set_binding(ShortcutAction::SelectSlot2, ctrl_alt(ShortcutKey::Num1), true);
        let swapped = mgr.sync(&cfg);
        assert_eq!(swapped.active_count(), 2);
        assert_eq!(swapped.issue_count(), 0);
    }
}

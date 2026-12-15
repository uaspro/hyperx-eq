//! Per-game slots: the headset plays an app's slot while that app is in front.
//!
//! Rules in `[auto_slots]` map executable names to an onboard slot. When the feature is on, the
//! daemon hooks foreground changes on its tray thread ([`ForegroundHook`], no polling) and hands
//! each one to a worker thread ([`run`]). The worker runs it through [`AutoSwitch`] and switches
//! with the same SelectSlot request a tray click sends, so lock mode, offline handling and station
//! cues behave the same. Selecting a slot writes nothing to flash.
//!
//! When the app a rule switched for ends, the slot from before comes back. Switching to another
//! app does not switch back, and a slot picked by hand (station wheel, tray, window) wins until the
//! matched app comes to the front again.

use crate::protocol::ONBOARD_EQ_SLOT_COUNT;
use crate::{log_info, log_warn};

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, SetEvent, WaitForMultipleObjects,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_SYSTEM_FOREGROUND, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow,
    GetWindowLongW, GetWindowThreadProcessId, IsWindowVisible, OBJID_WINDOW,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_TOOLWINDOW,
};

/// Foreground changes kept for the worker while it is busy switching; older ones are dropped.
const INBOX_LIMIT: usize = 32;

/// `[auto_slots]` in `config.toml`: which apps switch the headset to which slot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoSlotsConfig {
    /// "Switch slots for apps". Off by default, also for configs written before it existed.
    #[serde(default)]
    pub enabled: bool,
    /// One rule per app, in the order they were added.
    #[serde(default)]
    pub rules: Vec<AutoSlotRule>,
}

/// One app and the slot the headset plays while it is in front.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoSlotRule {
    /// Executable file name, such as `game.exe`; letter case does not matter.
    pub exe: String,
    /// Onboard slot 1..=3.
    pub slot: u8,
}

impl AutoSlotsConfig {
    /// Whether the daemon has anything to watch.
    pub fn is_active(&self) -> bool {
        self.enabled && !self.rules.is_empty()
    }

    /// The slot for the app whose executable is `exe` (a file name or a full path).
    pub fn slot_for(&self, exe: &str) -> Option<u8> {
        let name = exe_name(exe);
        if name.is_empty() {
            return None;
        }
        self.rules
            .iter()
            .find(|r| same_app(&r.exe, name))
            .map(|r| r.slot)
            .filter(|slot| (1..=ONBOARD_EQ_SLOT_COUNT as u8).contains(slot))
    }

    /// Apps that switch to `slot`, in the order they were added.
    pub fn apps_for(&self, slot: u8) -> impl Iterator<Item = &str> {
        self.rules
            .iter()
            .filter(move |r| r.slot == slot)
            .map(|r| r.exe.as_str())
    }

    /// Switch to `slot` for `exe`. An app has one slot, so this moves it from any other.
    pub fn add(&mut self, exe: &str, slot: u8) {
        let name = exe_name(exe);
        if name.is_empty() {
            return;
        }
        self.remove(name);
        self.rules.push(AutoSlotRule {
            exe: name.to_owned(),
            slot,
        });
    }

    /// Stop switching for `exe`.
    pub fn remove(&mut self, exe: &str) {
        let name = exe_name(exe);
        self.rules.retain(|r| !same_app(&r.exe, name));
    }
}

/// File name of an executable path, such as `game.exe` for `C:\Games\game.exe`.
pub fn exe_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path).trim()
}

/// Windows file names ignore letter case.
fn same_app(a: &str, b: &str) -> bool {
    let (a, b) = (exe_name(a), exe_name(b));
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

/// What happened, as the worker hands it to the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A window of process `pid` came to the front. `exe` is its executable file name, empty when
    /// Windows would not tell.
    Foreground { pid: u32, exe: String },
    /// Process `pid` ended.
    Exited { pid: u32 },
}

/// What the daemon knows when an event arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotView {
    pub settings: AutoSlotsConfig,
    /// The slot the headset plays now.
    pub current: u8,
    /// The headset is connected and EQ is on; nothing switches otherwise.
    pub live: bool,
}

/// The app a rule switched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Active {
    pid: u32,
    slot: u8,
    /// The slot that played before the first switch; it comes back when the app ends.
    restore: u8,
}

/// The per-game slot rules as a state machine: foreground changes and process exits in, slots to
/// select out. Pure, so every rule is tested without Windows.
#[derive(Debug, Default)]
pub struct AutoSwitch {
    /// The process whose window is in front.
    foreground: Option<u32>,
    active: Option<Active>,
}

impl AutoSwitch {
    /// Run `event` through the rules; `Some(slot)` is the slot to select now.
    pub fn handle(&mut self, event: &Event, view: &SlotView) -> Option<u8> {
        match event {
            Event::Foreground { pid, exe } => self.foreground(*pid, exe, view),
            Event::Exited { pid } => self.exited(*pid, view),
        }
    }

    /// The process whose exit brings the earlier slot back.
    pub fn watched(&self) -> Option<u32> {
        self.active.map(|a| a.pid)
    }

    fn foreground(&mut self, pid: u32, exe: &str, view: &SlotView) -> Option<u8> {
        // Another window of the app already in front (a dialog, the game after its splash) is
        // not the app coming back, so it never overrides a slot picked by hand meanwhile.
        if self.foreground.replace(pid) == Some(pid) {
            return None;
        }
        if !view.settings.enabled {
            self.active = None;
            return None;
        }
        // Another app in front leaves the slot alone: alt-tab does not switch back.
        let slot = view.settings.slot_for(exe)?;
        if !view.live {
            return None;
        }
        let restore = self.active.map_or(view.current, |a| a.restore);
        self.active = Some(Active { pid, slot, restore });
        (view.current != slot).then_some(slot)
    }

    fn exited(&mut self, pid: u32, view: &SlotView) -> Option<u8> {
        if self.foreground == Some(pid) {
            self.foreground = None;
        }
        let active = self.active.filter(|a| a.pid == pid)?;
        self.active = None;
        // A slot picked by hand since the switch wins; so does a headset that is gone.
        (view.settings.enabled
            && view.live
            && view.current == active.slot
            && active.restore != active.slot)
            .then_some(active.restore)
    }
}

/// A Win32 handle this side owns; closed when dropped. Stored as `usize` so it can cross threads.
pub struct OwnedHandle(usize);

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0 as HANDLE
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.raw()) };
    }
}

/// One foreground change as the hook saw it.
struct Seen {
    pid: u32,
    exe: String,
    /// The process, opened for waiting on its exit; `None` when Windows refused.
    process: Option<OwnedHandle>,
}

/// Foreground changes from the tray thread's hook, waiting for the worker.
pub struct Inbox {
    queue: Mutex<VecDeque<Seen>>,
    /// Auto-reset event that wakes the worker.
    signal: OwnedHandle,
    stopped: AtomicBool,
}

impl Inbox {
    pub fn new() -> Option<Arc<Self>> {
        let signal = unsafe { CreateEventW(null(), 0, 0, null()) };
        if signal.is_null() {
            return None;
        }
        Some(Arc::new(Self {
            queue: Mutex::new(VecDeque::new()),
            signal: OwnedHandle(signal as usize),
            stopped: AtomicBool::new(false),
        }))
    }

    fn push(&self, seen: Seen) {
        if let Ok(mut queue) = self.queue.lock() {
            if queue.len() >= INBOX_LIMIT {
                queue.pop_front();
            }
            queue.push_back(seen);
        }
        unsafe { SetEvent(self.signal.raw()) };
    }

    /// End [`run`].
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        unsafe { SetEvent(self.signal.raw()) };
    }
}

/// The app a rule switched for, opened so its exit wakes the worker.
struct Watched {
    pid: u32,
    exe: String,
    process: OwnedHandle,
}

/// The worker: waits, without polling, for a foreground change or for the watched app to end,
/// runs it through the rules with a fresh `view`, and calls `select` for every switch. `select`
/// returns once the headset answered, so the next event sees the slot it picked.
pub fn run(inbox: &Inbox, view: impl Fn() -> SlotView, mut select: impl FnMut(u8)) {
    let mut rules = AutoSwitch::default();
    let mut watched: Option<Watched> = None;
    loop {
        let handles = [
            inbox.signal.raw(),
            watched.as_ref().map_or(null_mut(), |w| w.process.raw()),
        ];
        let count = if watched.is_some() { 2 } else { 1 };
        let woke = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE) };
        if inbox.stopped.load(Ordering::Acquire) {
            break;
        }
        if woke == WAIT_OBJECT_0 + 1 {
            if let Some(gone) = watched.take()
                && let Some(slot) = rules.handle(&Event::Exited { pid: gone.pid }, &view())
            {
                log_info!("Per-game slots: {} closed, back to Slot {slot}", gone.exe);
                select(slot);
            }
        } else if woke != WAIT_OBJECT_0 {
            log_warn!("Per-game slots: waiting failed (result {woke}); the app is no longer watched");
            if watched.take().is_none() {
                break;
            }
        }

        let seen: Vec<Seen> = inbox
            .queue
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for Seen { pid, exe, process } in seen {
            let event = Event::Foreground {
                pid,
                exe: exe.clone(),
            };
            let slot = rules.handle(&event, &view());
            if rules.watched() == Some(pid) && watched.as_ref().map(|w| w.pid) != Some(pid) {
                watched = process.map(|process| Watched { pid, exe: exe.clone(), process });
                if watched.is_none() {
                    log_warn!("Per-game slots: cannot watch {exe}; its slot stays after it closes");
                }
            }
            if let Some(slot) = slot {
                log_info!("Per-game slots: {exe} is in front, switching to Slot {slot}");
                select(slot);
            }
        }
        if watched.as_ref().map(|w| w.pid) != rules.watched() {
            watched = None;
        }
    }
}

thread_local! {
    /// Where the foreground hook installed on this thread delivers.
    static HOOK_INBOX: RefCell<Option<Arc<Inbox>>> = const { RefCell::new(None) };
}

/// The installed foreground hook; dropping it removes the hook.
pub struct ForegroundHook(HWINEVENTHOOK);

impl ForegroundHook {
    /// Watch foreground changes and hand them to `inbox`. The calling thread must pump messages:
    /// Windows calls the hook from that thread's message loop.
    pub fn install(inbox: Arc<Inbox>) -> Option<Self> {
        HOOK_INBOX.with(|sink| *sink.borrow_mut() = Some(inbox));
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                null_mut(),
                Some(on_foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_null() {
            HOOK_INBOX.with(|sink| sink.borrow_mut().take());
            return None;
        }
        Some(Self(hook))
    }
}

impl Drop for ForegroundHook {
    fn drop(&mut self) {
        unsafe { UnhookWinEvent(self.0) };
        HOOK_INBOX.with(|sink| sink.borrow_mut().take());
    }
}

unsafe extern "system" fn on_foreground(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND
        || hwnd.is_null()
        || id_object != OBJID_WINDOW
        || id_child != CHILDID_SELF as i32
    {
        return;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 {
        return;
    }
    let (exe, process) = open_process(pid);
    HOOK_INBOX.with(|sink| {
        if let Some(inbox) = sink.borrow().as_ref() {
            inbox.push(Seen { pid, exe, process });
        }
    });
}

/// The executable name of process `pid`, and the process opened for waiting on its exit.
fn open_process(pid: u32) -> (String, Option<OwnedHandle>) {
    let handle = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid)
    };
    if !handle.is_null() {
        let process = OwnedHandle(handle as usize);
        return (image_name(process.raw()), Some(process));
    }
    (process_name(pid), None)
}

/// The executable name of process `pid`, empty when Windows would not tell.
fn process_name(pid: u32) -> String {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return String::new();
    }
    let process = OwnedHandle(handle as usize);
    image_name(process.raw())
}

fn image_name(process: HANDLE) -> String {
    let mut path = vec![0u16; 32_768];
    let mut len = path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len) }
        == 0
    {
        return String::new();
    }
    exe_name(&String::from_utf16_lossy(&path[..len as usize])).to_owned()
}

/// Executable names of the apps with a window on the desktop now, sorted and each once, without
/// HyperX EQ itself: the "Add app" list. Read-only; sends no messages to other apps.
pub fn window_apps() -> Vec<String> {
    unsafe extern "system" fn collect(hwnd: HWND, pids: LPARAM) -> BOOL {
        let pids = unsafe { &mut *(pids as *mut Vec<u32>) };
        if app_window(hwnd) {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid != 0 && !pids.contains(&pid) {
                pids.push(pid);
            }
        }
        1
    }
    let mut pids: Vec<u32> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut pids as *mut Vec<u32> as LPARAM) };
    let own = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    tidy_app_names(pids.into_iter().map(process_name), &own)
}

/// A window Alt+Tab would show: visible, not owned by another window, not a tool window and
/// not hidden by the desktop compositor.
fn app_window(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        IsWindowVisible(hwnd) != 0
            && GetWindow(hwnd, GW_OWNER).is_null()
            && (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) == 0
            && !(DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                &mut cloaked as *mut u32 as *mut core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            ) == 0
                && cloaked != 0)
    }
}

/// Each name once (letter case aside), sorted, without empty names and `own`.
fn tidy_app_names(names: impl IntoIterator<Item = String>, own: &str) -> Vec<String> {
    let mut apps: Vec<String> = Vec::new();
    for name in names {
        if name.is_empty() || same_app(&name, own) || apps.iter().any(|a| same_app(a, &name)) {
            continue;
        }
        apps.push(name);
    }
    apps.sort_by_key(|a| a.to_lowercase());
    apps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    fn rules(pairs: &[(&str, u8)]) -> AutoSlotsConfig {
        let mut settings = AutoSlotsConfig {
            enabled: true,
            rules: Vec::new(),
        };
        for (exe, slot) in pairs {
            settings.add(exe, *slot);
        }
        settings
    }

    fn view(settings: &AutoSlotsConfig, current: u8) -> SlotView {
        SlotView {
            settings: settings.clone(),
            current,
            live: true,
        }
    }

    fn focus(pid: u32, exe: &str) -> Event {
        Event::Foreground {
            pid,
            exe: exe.to_owned(),
        }
    }

    const GAME: u32 = 4100;
    const BROWSER: u32 = 4200;
    const RACER: u32 = 4300;

    #[test]
    fn rules_match_the_executable_name_in_any_letter_case() {
        let settings = rules(&[("game.exe", 2), ("Racer.EXE", 3)]);
        assert_eq!(settings.slot_for("game.exe"), Some(2));
        assert_eq!(settings.slot_for("GAME.EXE"), Some(2));
        assert_eq!(settings.slot_for("racer.exe"), Some(3));
        assert_eq!(settings.slot_for(r"C:\Games\Game.exe"), Some(2));
        assert_eq!(settings.slot_for("D:/Games/RACER.exe"), Some(3));
        for other in ["game", "notgame.exe", "game.exe.bak", "", "browser.exe"] {
            assert_eq!(settings.slot_for(other), None, "{other}");
        }
        // A slot outside 1..=3 (typed into config.toml) never matches.
        let typed = AutoSlotsConfig {
            enabled: true,
            rules: vec![AutoSlotRule {
                exe: "game.exe".to_owned(),
                slot: 4,
            }],
        };
        assert_eq!(typed.slot_for("game.exe"), None);
    }

    #[test]
    fn an_app_has_one_slot_and_can_be_removed() {
        let mut settings = rules(&[("game.exe", 2), ("voice.exe", 2), ("racer.exe", 3)]);
        assert_eq!(settings.apps_for(2).collect::<Vec<_>>(), ["game.exe", "voice.exe"]);
        // Adding an app again, in another letter case, moves it.
        settings.add("GAME.exe", 3);
        assert_eq!(settings.apps_for(2).collect::<Vec<_>>(), ["voice.exe"]);
        assert_eq!(settings.apps_for(3).collect::<Vec<_>>(), ["racer.exe", "GAME.exe"]);
        assert_eq!(settings.slot_for("game.exe"), Some(3));
        settings.remove("game.EXE");
        assert_eq!(settings.slot_for("game.exe"), None);
        settings.add("", 1);
        settings.add(r"C:\Apps\", 1);
        assert_eq!(settings.rules.len(), 2);
    }

    #[test]
    fn the_feature_is_off_by_default_and_does_nothing_while_off() {
        let off = AutoSlotsConfig::default();
        assert!(!off.enabled && off.rules.is_empty() && !off.is_active());
        assert!(!rules(&[]).is_active());
        assert!(rules(&[("game.exe", 2)]).is_active());

        let mut settings = rules(&[("game.exe", 2)]);
        settings.enabled = false;
        let mut auto = AutoSwitch::default();
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &view(&settings, 1)), None);
        assert_eq!(auto.watched(), None);
        assert_eq!(auto.handle(&Event::Exited { pid: GAME }, &view(&settings, 1)), None);
    }

    #[test]
    fn a_matched_app_selects_its_slot_and_its_exit_restores_the_slot_from_before() {
        let settings = rules(&[("game.exe", 2)]);
        let mut auto = AutoSwitch::default();
        assert_eq!(auto.handle(&focus(BROWSER, "browser.exe"), &view(&settings, 1)), None);
        assert_eq!(auto.handle(&focus(GAME, "Game.exe"), &view(&settings, 1)), Some(2));
        assert_eq!(auto.watched(), Some(GAME));

        // Alt-tab away does not switch back, and coming back to the slot it plays switches nothing.
        assert_eq!(auto.handle(&focus(BROWSER, "browser.exe"), &view(&settings, 2)), None);
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &view(&settings, 2)), None);
        assert_eq!(auto.handle(&focus(BROWSER, "browser.exe"), &view(&settings, 2)), None);

        // Another process ending changes nothing; the game ending brings Slot 1 back once.
        assert_eq!(auto.handle(&Event::Exited { pid: BROWSER }, &view(&settings, 2)), None);
        assert_eq!(auto.handle(&Event::Exited { pid: GAME }, &view(&settings, 2)), Some(1));
        assert_eq!(auto.watched(), None);
        assert_eq!(auto.handle(&Event::Exited { pid: GAME }, &view(&settings, 1)), None);

        // Already on the app's slot: nothing to select and nothing to restore.
        assert_eq!(auto.handle(&focus(GAME + 1, "game.exe"), &view(&settings, 2)), None);
        assert_eq!(auto.handle(&Event::Exited { pid: GAME + 1 }, &view(&settings, 2)), None);
    }

    #[test]
    fn a_manual_wheel_turn_wins_until_the_matched_app_is_focused_again() {
        let settings = rules(&[("game.exe", 2)]);
        let mut auto = AutoSwitch::default();
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &view(&settings, 1)), Some(2));

        // The wheel moves to Slot 3 while the game is in front: another window of the game
        // (a dialog) is not the game coming back, so the wheel's slot stays.
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &view(&settings, 3)), None);
        assert_eq!(auto.handle(&focus(BROWSER, "browser.exe"), &view(&settings, 3)), None);
        // Focusing the game again selects its slot again.
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &view(&settings, 3)), Some(2));
        // ...and its exit still brings back the slot from before the game.
        assert_eq!(auto.handle(&Event::Exited { pid: GAME }, &view(&settings, 2)), Some(1));

        // A wheel turn that is still in place when the game ends wins: nothing is restored.
        assert_eq!(auto.handle(&focus(GAME + 1, "game.exe"), &view(&settings, 1)), Some(2));
        assert_eq!(auto.handle(&Event::Exited { pid: GAME + 1 }, &view(&settings, 3)), None);
    }

    #[test]
    fn switching_between_matched_apps_restores_the_slot_from_before_the_first() {
        let settings = rules(&[("game.exe", 2), ("racer.exe", 3)]);
        let mut auto = AutoSwitch::default();
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &view(&settings, 1)), Some(2));
        assert_eq!(auto.handle(&focus(RACER, "racer.exe"), &view(&settings, 2)), Some(3));
        assert_eq!(auto.watched(), Some(RACER));
        // The game is no longer the app in charge, so its exit changes nothing.
        assert_eq!(auto.handle(&Event::Exited { pid: GAME }, &view(&settings, 3)), None);
        assert_eq!(auto.handle(&Event::Exited { pid: RACER }, &view(&settings, 3)), Some(1));
    }

    #[test]
    fn nothing_switches_while_the_headset_is_offline() {
        let settings = rules(&[("game.exe", 2)]);
        let offline = SlotView {
            live: false,
            ..view(&settings, 1)
        };
        let mut auto = AutoSwitch::default();
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &offline), None);
        assert_eq!(auto.watched(), None);

        // A game that started while online and ends while offline restores nothing.
        assert_eq!(auto.handle(&focus(BROWSER, "browser.exe"), &view(&settings, 1)), None);
        assert_eq!(auto.handle(&focus(GAME, "game.exe"), &view(&settings, 1)), Some(2));
        let offline = SlotView {
            current: 2,
            ..offline
        };
        assert_eq!(auto.handle(&Event::Exited { pid: GAME }, &offline), None);
        assert_eq!(auto.watched(), None);
    }

    #[test]
    fn the_add_app_list_has_each_app_once_sorted_without_hyperx_eq() {
        let names = ["racer.exe", "", "Game.exe", "hyperx-eq.exe", "voice.exe", "game.exe"]
            .map(str::to_owned);
        assert_eq!(
            tidy_app_names(names, "HyperX-EQ.exe"),
            ["Game.exe", "racer.exe", "voice.exe"]
        );
        // The real list follows the same rules (read-only; whatever apps are open). It leaves out
        // the running executable, which under test is the test binary; an installed HyperX EQ with
        // a window open is just another app here.
        let open = window_apps();
        let own = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        assert_eq!(tidy_app_names(open.clone(), &own), open);
    }

    /// A waitable stand-in for a process: signalling it is the process ending.
    fn fake_process() -> (OwnedHandle, usize) {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        assert!(!event.is_null());
        (OwnedHandle(event as usize), event as usize)
    }

    #[test]
    fn the_worker_switches_on_foreground_changes_and_on_exit_without_polling() {
        let inbox = Inbox::new().unwrap();
        let settings = rules(&[("game.exe", 2)]);
        let shown = Arc::new(Mutex::new(view(&settings, 1)));
        let (picked, selects) = mpsc::channel();
        let worker = {
            let (inbox, shown) = (Arc::clone(&inbox), Arc::clone(&shown));
            thread::spawn(move || {
                run(
                    &inbox,
                    || shown.lock().unwrap().clone(),
                    |slot| {
                        // The headset answers before `select` returns.
                        shown.lock().unwrap().current = slot;
                        picked.send(slot).unwrap();
                    },
                )
            })
        };
        let quiet = Duration::from_millis(150);
        let (game, game_exit) = fake_process();
        inbox.push(Seen {
            pid: GAME,
            exe: "game.exe".to_owned(),
            process: Some(game),
        });
        assert_eq!(selects.recv_timeout(Duration::from_secs(5)), Ok(2));
        inbox.push(Seen {
            pid: BROWSER,
            exe: "browser.exe".to_owned(),
            process: None,
        });
        assert!(selects.recv_timeout(quiet).is_err());

        // The game ending wakes the worker and brings Slot 1 back.
        unsafe { SetEvent(game_exit as HANDLE) };
        assert_eq!(selects.recv_timeout(Duration::from_secs(5)), Ok(1));
        assert!(selects.recv_timeout(quiet).is_err());

        inbox.stop();
        worker.join().unwrap();
    }
}

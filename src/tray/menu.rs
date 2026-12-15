//! The tray icon's context menu.

use super::requests::{request_audio_change, request_battery_cue, request_profile_op};
use super::{
    IDM_MICROPHONE, IDM_OPEN_UI, IDM_QUIT, IDM_SHOW_BATTERY, IDM_SLOT_1, IDM_SLOT_2, IDM_SLOT_3,
    IDM_STARTUP, IDM_STATUS, IDM_TOGGLE_EQ, ProfileOp, WindowContext,
};
use crate::engine::{AudioChange, MicrophoneChange};
use crate::ipc::{DaemonState, IpcResponse, MicrophoneState};
use crate::log_warn;
use crate::protocol::ONBOARD_EQ_SLOT_COUNT;
use crate::startup::{is_startup_enabled, to_wide};

use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::thread;

use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MB_ICONWARNING, MB_OK, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MessageBoxW, PostMessageW,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, WM_COMMAND,
};

/// "Show battery on station" needs a live headset with a known charge, and no alert switch.
pub(super) fn battery_check_available(st: &DaemonState) -> bool {
    st.connection.audio_is_live() && st.battery.is_some()
}

/// One row of the tray menu: its command (0 for separators), Win32 flags and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MenuItem {
    pub(super) id: usize,
    pub(super) flags: u32,
    pub(super) text: String,
}

impl MenuItem {
    fn new(id: usize, flags: u32, text: impl Into<String>) -> Self {
        Self {
            id,
            flags,
            text: text.into(),
        }
    }

    fn separator() -> Self {
        Self::new(0, MF_SEPARATOR, "")
    }
}

/// The tray menu (decision D8): version, status, Open, EQ on, the three slots, the microphone,
/// Show battery on station, Start with Windows and Quit. Settings > Troubleshooting has the rest.
pub(super) fn tray_menu(st: &DaemonState, headline: &str, startup_enabled: bool) -> Vec<MenuItem> {
    let checked = |on: bool| MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED };
    let grayed = |enabled: bool| MF_STRING | if enabled { 0 } else { MF_GRAYED };
    let live = st.connection.audio_is_live();
    let supported_slots = st
        .onboard_profiles
        .as_ref()
        .map_or(ONBOARD_EQ_SLOT_COUNT as u8, |p| p.supported_slots);
    let active_slot = st
        .onboard_profiles
        .as_ref()
        .and_then(|p| p.confirmed_active_slot)
        .unwrap_or(st.config.onboard_slot);
    let (mic_label, mic_action) = tray_microphone_action(st.live_microphone());

    let mut items = vec![
        MenuItem::new(
            IDM_STATUS,
            MF_STRING | MF_GRAYED,
            format!("HyperX EQ {}", env!("CARGO_PKG_VERSION")),
        ),
        MenuItem::new(IDM_STATUS, MF_STRING | MF_GRAYED, headline),
        MenuItem::separator(),
        MenuItem::new(IDM_OPEN_UI, MF_STRING, "Open HyperX EQ"),
        MenuItem::new(IDM_TOGGLE_EQ, checked(st.config.enabled), "EQ on"),
        MenuItem::separator(),
    ];
    for (slot, id) in (1..=3u8).zip([IDM_SLOT_1, IDM_SLOT_2, IDM_SLOT_3]) {
        let mut flags = grayed(live && slot <= supported_slots);
        if active_slot == slot {
            flags |= MF_CHECKED;
        }
        items.push(MenuItem::new(
            id,
            flags,
            format!("Slot {slot}: {}", st.config.slot_name(slot)),
        ));
    }
    items.extend([
        MenuItem::separator(),
        MenuItem::new(IDM_MICROPHONE, grayed(mic_action.is_some()), mic_label),
        MenuItem::new(
            IDM_SHOW_BATTERY,
            grayed(battery_check_available(st)),
            "Show battery on station",
        ),
        MenuItem::separator(),
        MenuItem::new(IDM_STARTUP, checked(startup_enabled), "Start with Windows"),
        MenuItem::separator(),
        MenuItem::new(IDM_QUIT, MF_STRING, "Quit"),
    ]);
    items
}

pub(super) unsafe fn show_context_menu(ctx: &WindowContext) {
    let headline = match ctx.shared.status.lock() {
        Ok(s) => s.headline.clone(),
        Err(_) => "HyperX EQ".to_string(),
    };
    let startup_enabled = is_startup_enabled();
    let Ok((items, mic_action)) = ctx.shared.daemon_state.lock().map(|st| {
        (
            tray_menu(&st, &headline, startup_enabled),
            tray_microphone_action(st.live_microphone()).1,
        )
    }) else {
        return;
    };

    let hmenu = unsafe { CreatePopupMenu() };
    if hmenu.is_null() {
        return;
    }

    unsafe {
        for item in &items {
            if item.flags & MF_SEPARATOR != 0 {
                AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
            } else {
                AppendMenuW(hmenu, item.flags, item.id, to_wide(&item.text).as_ptr());
            }
        }

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(ctx.hwnd);
        let selected = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            ctx.hwnd,
            null(),
        ) as usize;
        DestroyMenu(hmenu);
        if selected == IDM_MICROPHONE {
            if let Some((change, session)) = mic_action {
                let shared = Arc::clone(&ctx.shared);
                thread::spawn(move || {
                    if let IpcResponse::Error(message) =
                        request_audio_change(&shared, change, Some(session))
                    {
                        log_warn!("Tray microphone action failed: {message}");
                        MessageBoxW(
                            null_mut(),
                            to_wide(&message).as_ptr(),
                            to_wide("HyperX EQ microphone").as_ptr(),
                            MB_OK | MB_ICONWARNING,
                        );
                    }
                });
            }
        } else if matches!(selected, IDM_SLOT_1 | IDM_SLOT_2 | IDM_SLOT_3) {
            let slot = match selected {
                IDM_SLOT_1 => 1,
                IDM_SLOT_2 => 2,
                _ => 3,
            };
            let shared = Arc::clone(&ctx.shared);
            thread::spawn(move || {
                if let IpcResponse::Error(message) =
                    request_profile_op(&shared, ProfileOp::SelectSlot { slot })
                {
                    log_warn!("Tray profile switch failed: {message}");
                    MessageBoxW(
                        null_mut(),
                        to_wide(&message).as_ptr(),
                        to_wide("HyperX EQ profiles").as_ptr(),
                        MB_OK | MB_ICONWARNING,
                    );
                }
            });
        } else if selected == IDM_SHOW_BATTERY {
            let shared = Arc::clone(&ctx.shared);
            thread::spawn(move || {
                if let IpcResponse::Error(message) = request_battery_cue(&shared) {
                    log_warn!("Tray battery check cue failed: {message}");
                    MessageBoxW(
                        null_mut(),
                        to_wide(&message).as_ptr(),
                        to_wide("HyperX EQ station indicators").as_ptr(),
                        MB_OK | MB_ICONWARNING,
                    );
                }
            });
        } else if selected != 0 {
            PostMessageW(ctx.hwnd, WM_COMMAND, selected, 0);
        }
    }
}

pub(crate) fn tray_microphone_action(
    mic: Option<MicrophoneState>,
) -> (&'static str, Option<(AudioChange, u64)>) {
    let Some(mic) = mic else {
        return ("Microphone status unavailable", None);
    };
    let label = if mic.muted {
        "Unmute microphone (muted)"
    } else {
        "Mute microphone (live)"
    };
    (
        label,
        Some((
            AudioChange::Microphone(MicrophoneChange::Mute(!mic.muted)),
            mic.session,
        )),
    )
}

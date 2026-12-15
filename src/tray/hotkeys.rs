//! Global shortcuts: registering them, and running a pressed one through the same daemon paths
//! as the window and the tray menu.

use super::requests::{request_audio_change, request_battery_cue, request_profile_op};
use super::{ProfileOp, SharedState, WindowContext};
use crate::engine::{AudioChange, MicrophoneChange};
use crate::ipc::IpcResponse;
use crate::protocol::{CHAT_MIX_CENTER, CHAT_MIX_MAX, CHAT_MIX_MIN, format_chat_mix_raw};
use crate::shortcuts::{ShortcutAction, ShortcutsRuntimeState};
use crate::{log_info, log_warn};

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

pub(super) fn reload_hotkeys(ctx: &WindowContext) {
    let shortcuts_cfg = ctx
        .shared
        .daemon_state
        .lock()
        .map(|st| st.config.shortcuts.clone())
        .unwrap_or_default();
    let status = match ctx.hotkeys.lock() {
        Ok(mut mgr) => mgr.sync(&shortcuts_cfg),
        Err(_) => return,
    };
    let active = status.active_count();
    let issues = status.issue_count();
    if let Ok(mut st) = ctx.shared.daemon_state.lock() {
        let prev_feedback = st.shortcuts.as_ref().and_then(|s| s.last_feedback.clone());
        let mut next = status;
        next.last_feedback = prev_feedback;
        st.shortcuts = Some(next);
    }
    if shortcuts_cfg.enabled {
        log_info!("Global shortcuts synced: {active} active, {issues} conflict/error(s)");
    } else {
        log_info!("Global shortcuts disabled (0 registered)");
    }
}

fn record_shortcut_feedback(shared: &SharedState, message: String) {
    if let Ok(mut st) = shared.daemon_state.lock() {
        let entry = st
            .shortcuts
            .get_or_insert_with(ShortcutsRuntimeState::default);
        entry.last_feedback = Some(message);
    }
}

pub(super) fn dispatch_shortcut_async(shared: &Arc<SharedState>, action: ShortcutAction) {
    if shared
        .shortcut_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let worker_shared = Arc::clone(shared);
    thread::spawn(move || {
        struct InFlightGuard(Arc<SharedState>);
        impl Drop for InFlightGuard {
            fn drop(&mut self) {
                self.0.shortcut_in_flight.store(false, Ordering::Release);
            }
        }
        let _guard = InFlightGuard(Arc::clone(&worker_shared));
        match execute_shortcut_action(&worker_shared, action) {
            Ok(msg) => {
                log_info!("Global shortcut executed: {msg}");
                record_shortcut_feedback(&worker_shared, msg);
            }
            Err(err) => {
                log_warn!("Global shortcut `{}` skipped: {err}", action.label());
                record_shortcut_feedback(
                    &worker_shared,
                    format!("{}: {err}", action.label()),
                );
            }
        }
    });
}

/// Route a triggered PC global shortcut through the exact same verified daemon handlers
/// as the UI and tray menu. Never runs on startup or reconnect, and never unmutes without
/// an explicit user hotkey trigger and a confirmed live microphone session.
pub(super) fn execute_shortcut_action(
    shared: &SharedState,
    action: ShortcutAction,
) -> Result<String, String> {
    let (live, chat_mix_level, playback_muted, live_mic) = {
        let st = shared.daemon_state.lock().unwrap();
        (
            st.connection.audio_is_live(),
            st.chat_mix_level,
            st.playback_muted,
            st.live_microphone(),
        )
    };

    let finish = |resp: IpcResponse, ok_msg: String| match resp {
        IpcResponse::Ok(_) | IpcResponse::State(_) => Ok(ok_msg),
        IpcResponse::Error(err) => Err(err),
    };

    match action {
        ShortcutAction::ChatMixTowardGame => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            let Some(current) = chat_mix_level else {
                return Err("Game/Chat mix status is not available yet".to_owned());
            };
            let next = current.saturating_sub(1).clamp(CHAT_MIX_MIN, CHAT_MIX_MAX);
            let label = format_chat_mix_raw(next).unwrap_or_else(|| format!("raw {next}"));
            if next == current {
                return Ok(format!("Game/Chat already at {label}"));
            }
            finish(
                request_audio_change(shared, AudioChange::ChatMix { level: next }, None),
                format!("Game/Chat set to {label}"),
            )
        }
        ShortcutAction::ChatMixTowardChat => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            let Some(current) = chat_mix_level else {
                return Err("Game/Chat mix status is not available yet".to_owned());
            };
            let next = current.saturating_add(1).clamp(CHAT_MIX_MIN, CHAT_MIX_MAX);
            let label = format_chat_mix_raw(next).unwrap_or_else(|| format!("raw {next}"));
            if next == current {
                return Ok(format!("Game/Chat already at {label}"));
            }
            finish(
                request_audio_change(shared, AudioChange::ChatMix { level: next }, None),
                format!("Game/Chat set to {label}"),
            )
        }
        ShortcutAction::ChatMixCenter => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            finish(
                request_audio_change(
                    shared,
                    AudioChange::ChatMix {
                        level: CHAT_MIX_CENTER,
                    },
                    None,
                ),
                "Game/Chat centered (0)".to_owned(),
            )
        }
        ShortcutAction::TogglePlaybackMute => {
            if !live {
                return Err("The headset is not connected".to_owned());
            }
            let Some(muted) = playback_muted else {
                return Err("Playback mute status is not available yet".to_owned());
            };
            let target = !muted;
            finish(
                request_audio_change(shared, AudioChange::PlaybackMute { muted: target }, None),
                if target {
                    "Playback muted".to_owned()
                } else {
                    "Playback unmuted".to_owned()
                },
            )
        }
        ShortcutAction::MuteMicrophone => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Mute(true)),
                    Some(mic.session),
                ),
                "Microphone muted".to_owned(),
            )
        }
        ShortcutAction::UnmuteMicrophone => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Mute(false)),
                    Some(mic.session),
                ),
                "Microphone unmuted".to_owned(),
            )
        }
        ShortcutAction::ToggleMicrophoneMute => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            let target = !mic.muted;
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Mute(target)),
                    Some(mic.session),
                ),
                if target {
                    "Microphone muted".to_owned()
                } else {
                    "Microphone unmuted".to_owned()
                },
            )
        }
        ShortcutAction::ToggleSidetone => {
            let Some(mic) = live_mic else {
                return Err("Microphone status is unavailable".to_owned());
            };
            let target = !mic.settings.monitoring;
            finish(
                request_audio_change(
                    shared,
                    AudioChange::Microphone(MicrophoneChange::Monitoring(target)),
                    Some(mic.session),
                ),
                if target {
                    "Sidetone enabled".to_owned()
                } else {
                    "Sidetone disabled".to_owned()
                },
            )
        }
        ShortcutAction::SelectSlot1 | ShortcutAction::SelectSlot2 | ShortcutAction::SelectSlot3 => {
            let slot = match action {
                ShortcutAction::SelectSlot1 => 1,
                ShortcutAction::SelectSlot2 => 2,
                _ => 3,
            };
            finish(
                request_profile_op(shared, ProfileOp::SelectSlot { slot }),
                format!("Selected onboard EQ Slot {slot}"),
            )
        }
        ShortcutAction::ShowBatteryOnStation => finish(
            request_battery_cue(shared),
            "Showed battery charge on base station".to_owned(),
        ),
    }
}

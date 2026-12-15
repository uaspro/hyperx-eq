//! Per-game slots: the foreground hook, and what the worker in `crate::autoswitch` needs from
//! the daemon.

use super::requests::request_profile_op;
use super::{ProfileOp, SharedState, WindowContext};
use crate::autoswitch::{ForegroundHook, SlotView};
use crate::ipc::IpcResponse;
use crate::{log_info, log_warn};

use std::sync::Arc;
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::GetLastError;

/// Hook foreground changes only while per-game slots are on and have rules.
pub(super) fn sync_auto_slots_hook(ctx: &WindowContext) {
    let Some(inbox) = &ctx.auto_inbox else {
        return;
    };
    let wanted = ctx
        .shared
        .daemon_state
        .lock()
        .is_ok_and(|st| st.config.auto_slots.is_active());
    let mut hook = ctx.auto_hook.borrow_mut();
    if wanted && hook.is_none() {
        *hook = ForegroundHook::install(Arc::clone(inbox));
        if hook.is_some() {
            log_info!("Per-game slots on: watching which app is in front");
        } else {
            log_warn!("Per-game slots: could not watch which app is in front (err={})", unsafe {
                GetLastError()
            });
        }
    } else if !wanted && hook.take().is_some() {
        log_info!("Per-game slots off");
    }
}

/// What the per-game slot rules need to know: the rules, the slot playing now, and whether the
/// headset is connected with EQ on.
pub(super) fn auto_slot_view(shared: &SharedState) -> SlotView {
    let st = shared.daemon_state.lock().unwrap();
    SlotView {
        settings: st.config.auto_slots.clone(),
        current: st
            .onboard_profiles
            .as_ref()
            .and_then(|p| p.confirmed_active_slot)
            .unwrap_or(st.config.onboard_slot),
        // With EQ off, selecting another slot would turn EQ back on and write the bypassed
        // slot's curve back to flash, so per-game slots wait until EQ is on again.
        live: st.connection.audio_is_live() && st.config.enabled,
    }
}

/// A per-game switch is the same SelectSlot request as a tray click: offline handling, lock mode
/// and the station cue behave alike, and no flash is written.
pub(super) fn auto_select_slot(shared: &SharedState, slot: u8) -> IpcResponse {
    if shared.stop_flag.load(Ordering::Acquire) {
        return IpcResponse::Error("The background service is stopping".to_owned());
    }
    let resp = request_profile_op(shared, ProfileOp::SelectSlot { slot });
    if let IpcResponse::Error(message) = &resp {
        log_warn!("Per-game slot switch to Slot {slot} failed: {message}");
    }
    resp
}

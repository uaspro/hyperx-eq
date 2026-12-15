//! Open and save dialogs for preset files (Win32 common dialogs). Each dialog runs on its own
//! thread, so requests to the background service keep flowing while it is open, and is owned by
//! the window so it stays on top of it. Reading and writing the files is in `crate::preset_io`.

use super::{WINDOW_TITLE, WorkerEvent};
use crate::preset_io::{self, ImportedPreset};
use crate::startup::to_wide;
use eframe::egui;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;
use windows_sys::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

/// How a preset file dialog ended.
#[derive(Debug)]
pub(super) enum PresetFileOutcome {
    /// Closed without picking a file.
    Cancelled,
    Imported(ImportedPreset),
    /// Saved under this file name.
    Exported(String),
    Failed(String),
}

const IMPORT_FILTER: &[(&str, &str)] = &[
    ("Presets and AutoEQ GraphicEQ files", "*.hxeq.json;*.json;*.txt"),
    ("All files", "*.*"),
];
const EXPORT_FILTER: &[(&str, &str)] = &[("HyperX EQ preset", "*.hxeq.json")];

/// Room for any path Windows can return.
const PATH_CHARS: usize = 32_768;

/// Run `dialog` on its own thread and hand its outcome to the window.
pub(super) fn spawn(
    tx: Sender<WorkerEvent>,
    ctx: egui::Context,
    dialog: impl FnOnce() -> PresetFileOutcome + Send + 'static,
) {
    thread::spawn(move || {
        let _ = tx.send(WorkerEvent::PresetFile(dialog()));
        ctx.request_repaint();
    });
}

/// Ask for a preset or AutoEQ file and read it.
pub(super) fn import() -> PresetFileOutcome {
    match pick_file(false, "Import a preset", IMPORT_FILTER, "") {
        Ok(Some(path)) => match preset_io::read_preset_file(&path) {
            Ok(preset) => PresetFileOutcome::Imported(preset),
            Err(e) => PresetFileOutcome::Failed(e),
        },
        Ok(None) => PresetFileOutcome::Cancelled,
        Err(e) => PresetFileOutcome::Failed(e),
    }
}

/// Ask where to save `name` and write it there.
pub(super) fn export(name: &str, gains_db: &[f32; 10]) -> PresetFileOutcome {
    let suggested = preset_io::export_file_name(name);
    match pick_file(true, "Export preset", EXPORT_FILTER, &suggested) {
        Ok(Some(path)) => match preset_io::write_preset_file(&path, name, gains_db) {
            Ok(()) => PresetFileOutcome::Exported(
                path.file_name()
                    .map_or(suggested, |n| n.to_string_lossy().into_owned()),
            ),
            Err(e) => PresetFileOutcome::Failed(e),
        },
        Ok(None) => PresetFileOutcome::Cancelled,
        Err(e) => PresetFileOutcome::Failed(e),
    }
}

/// `description\0patterns\0...\0\0`, the filter list the common dialogs read.
fn filter_list(filter: &[(&str, &str)]) -> Vec<u16> {
    let mut list = Vec::new();
    for (description, patterns) in filter {
        list.extend(description.encode_utf16().chain([0]));
        list.extend(patterns.encode_utf16().chain([0]));
    }
    list.push(0);
    list
}

/// Show the open (`save == false`) or save dialog. `Ok(None)` when the user cancels.
fn pick_file(
    save: bool,
    title: &str,
    filter: &[(&str, &str)],
    file_name: &str,
) -> Result<Option<PathBuf>, String> {
    let filter = filter_list(filter);
    let title = to_wide(title);
    let default_ext = to_wide("json");
    let window = to_wide(WINDOW_TITLE);
    let mut path = vec![0u16; PATH_CHARS];
    for (slot, c) in path.iter_mut().zip(file_name.encode_utf16().take(PATH_CHARS - 1)) {
        *slot = c;
    }

    // SAFETY: plain C struct; all-zero is its documented "unused" value for every field.
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    // SAFETY: the title buffer is NUL-terminated and outlives the call.
    ofn.hwndOwner = unsafe { FindWindowW(std::ptr::null(), window.as_ptr()) };
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = path.as_mut_ptr();
    ofn.nMaxFile = path.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;
    if save {
        ofn.Flags |= OFN_OVERWRITEPROMPT;
        ofn.lpstrDefExt = default_ext.as_ptr();
    } else {
        ofn.Flags |= OFN_FILEMUSTEXIST;
    }
    // SAFETY: every pointer in `ofn` refers to a buffer above that lives until the call returns,
    // and `nMaxFile` is the length of `path`.
    let picked = unsafe {
        if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        }
    };
    if picked == 0 {
        // SAFETY: no arguments; reads the calling thread's last dialog error.
        return match unsafe { CommDlgExtendedError() } {
            0 => Ok(None),
            code => Err(format!("The file dialog could not open (error 0x{code:X})")),
        };
    }
    let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    Ok(Some(PathBuf::from(OsString::from_wide(&path[..len]))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_list_pairs_descriptions_with_patterns_and_ends_twice() {
        let list = String::from_utf16(&filter_list(EXPORT_FILTER)).unwrap();
        assert_eq!(list, "HyperX EQ preset\0*.hxeq.json\0\0");
        let list = String::from_utf16(&filter_list(IMPORT_FILTER)).unwrap();
        assert_eq!(
            list,
            "Presets and AutoEQ GraphicEQ files\0*.hxeq.json;*.json;*.txt\0All files\0*.*\0\0"
        );
    }
}

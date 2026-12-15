//! Tiny thread-safe file + optional console logger (zero external dependencies).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

static CONSOLE_ENABLED: AtomicBool = AtomicBool::new(false);
static LOG_FILE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

pub fn init(enable_console: bool) {
    CONSOLE_ENABLED.store(enable_console, Ordering::Relaxed);
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = LOG_FILE.set(Mutex::new(Some(path)));
}

pub fn log_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("hyperx-eq").join("hyperx-eq.log")
}

pub fn write_line(level: &str, msg: &str) {
    let ts = format_timestamp();
    let line = format!("[{ts}] [{level}] {msg}\n");

    if CONSOLE_ENABLED.load(Ordering::Relaxed) {
        let _ = std::io::stderr().write_all(line.as_bytes());
    }

    if let Some(lock) = LOG_FILE.get()
        && let Ok(guard) = lock.lock()
        && let Some(path) = guard.as_ref()
    {
        if let Ok(meta) = fs::metadata(path)
            && meta.len() > MAX_LOG_BYTES
        {
            let backup = path.with_extension("log.old");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(path, &backup);
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Logs every panic before the release build aborts, so a daemon crash leaves a line in the log.
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        let message = panic_message(
            std::thread::current().name(),
            info.payload_as_str().unwrap_or("Box<dyn Any>"),
            location.as_deref(),
        );
        write_line("ERROR", &message);
        default_hook(info);
    }));
}

fn panic_message(thread: Option<&str>, message: &str, location: Option<&str>) -> String {
    format!(
        "Panic in thread '{}' at {}: {message}",
        thread.unwrap_or("<unnamed>"),
        location.unwrap_or("<unknown location>")
    )
}

fn format_timestamp() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let ms = dur.subsec_millis();
    // Civil date/time in UTC (Howard Hinnant algorithm)
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::log::write_line("INFO", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::log::write_line("WARN", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::log::write_line("ERROR", &format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- WP-D: Hardening and release ----

    #[test]
    fn panic_line_names_thread_location_and_message() {
        assert_eq!(
            panic_message(Some("ipc"), "index out of bounds", Some("src/ipc.rs:10:5")),
            "Panic in thread 'ipc' at src/ipc.rs:10:5: index out of bounds"
        );
        assert_eq!(
            panic_message(None, "boom", None),
            "Panic in thread '<unnamed>' at <unknown location>: boom"
        );
    }
}

//! Best-effort startup and crash diagnostics for a console-less GUI build.
//!
//! The release profile combines `windows_subsystem = "windows"`, `panic = "abort"` and
//! `strip = true`: a panic leaves no console text, no crash dialog and no symbolised stack, so
//! the window simply disappears. [`note`] appends a timestamped line to `leanget.log` next to
//! the config (Portable Mode: `<exe>\data\`), and [`note_panic`] turns a panic during startup
//! into a message the user can actually see.
//!
//! The log is user-private (`%APPDATA%\LeanGet\`), never uploaded, and capped by rotation.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SYSTEMMODAL, MessageBoxW};
use windows::core::HSTRING;

use crate::config::app_data_dir;
use crate::core::log_redact::redact_log_text;

/// Rotate once the log passes this size so a long-running session cannot grow it without bound.
const MAX_LOG_BYTES: u64 = 256 * 1024;

/// Characters of the panic message kept in the dialog; the full text always goes to the log.
const MAX_DIALOG_CHARS: usize = 400;

/// Panics before the first window is up are fatal for the whole app, so they also get a dialog.
static UI_READY: AtomicBool = AtomicBool::new(false);

/// Serializes appends so two threads cannot interleave directory creation, rotation, and writes
/// (a rotation racing an open would lose lines).
static LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `%APPDATA%\LeanGet\leanget.log`, or `<exe>\data\leanget.log` in Portable Mode.
pub fn log_path() -> PathBuf {
    app_data_dir().join("leanget.log")
}

/// Records one line. Diagnostics must never change the behaviour they observe, so write errors
/// are dropped on the floor.
pub fn note(message: &str) {
    #[cfg(feature = "chaos-hook")]
    crate::chaos_hook::record_diag_line(message);
    let _ = append_line(&log_path(), message);
}

/// Marks the UI as up: later panics are still logged, but no longer pop a modal dialog (a
/// download worker failing must not block the window behind a message box).
pub fn mark_ui_ready() {
    UI_READY.store(true, Ordering::Release);
}

/// Logs a panic and, while the app is still starting, shows it as a dialog.
pub fn note_panic(info: &PanicHookInfo<'_>) {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("unnamed");
    let location = info.location().map_or_else(
        || "unknown location".to_string(),
        |loc| format!("{}:{}", loc.file(), loc.line()),
    );
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");

    note(&format!("panic [{name}] at {location}: {message}"));

    if !UI_READY.load(Ordering::Acquire) {
        // The modal dialog must not run on the panicking thread: a startup
        // panic on the GPUI thread would re-enter via the modal pump. The
        // log note above is already durable; the dialog is best-effort.
        let text = format!("{message}\n\n{location}");
        let _ = std::thread::spawn(move || show_fatal(&text));
    }
}

/// Appends `message` as one timestamped line, creating the parent directory and rotating a full
/// log first. Kept separate from [`note`] so tests can drive an arbitrary path.
fn append_line(path: &Path, message: &str) -> std::io::Result<()> {
    // Poison recovery: a panic while holding the lock must not disable diagnostics for the rest
    // of the process. The guarded work has no partially observable state to corrupt.
    let _lock = match LOG_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    rotate_if_needed(path)?;
    if path
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        let _ = fs::remove_file(path);
    }
    // LG-043: bind the open to the path itself and verify the handle, so a
    // junction swapped in after the check above is refused, not followed.
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT
        opts.custom_flags(0x0020_0000);
    }
    let mut file = opts.open(path)?;
    if file
        .metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "diag log path is a reparse point; refusing to append",
        ));
    }
    writeln!(file, "{} {}", timestamp(), redact_log_text(message))
}

/// Moves `leanget.log` to `leanget.log.old` once it reaches [`MAX_LOG_BYTES`].
fn rotate_if_needed(path: &Path) -> std::io::Result<()> {
    let Ok(meta) = fs::metadata(path) else {
        return Ok(());
    };
    if meta.len() < MAX_LOG_BYTES {
        return Ok(());
    }
    let previous = path.with_extension("log.old");
    let _ = fs::remove_file(&previous);
    fs::rename(path, previous)
}

/// Local wall-clock timestamp with millisecond precision, e.g. `2026-12-01 14:07:03.118`.
fn timestamp() -> String {
    // SAFETY: `GetLocalTime` fills the returned `SYSTEMTIME` and cannot fail.
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

/// Last resort when LeanGet cannot continue but the process is still alive, for example when no
/// window could be created. Without this the app would vanish without a word.
///
/// Must be called **outside** a GPUI callback: the modal message loop would re-enter GPUI and
/// abort the process (see `AGENTS.md` section 5).
pub fn show_fatal(detail: &str) {
    let mut detail = redact_log_text(detail);
    if detail.chars().count() > MAX_DIALOG_CHARS {
        detail = detail.chars().take(MAX_DIALOG_CHARS).collect::<String>() + "…";
    }
    let body = format!(
        "LeanGet stopped.\n\n{detail}\n\nDetails: {}",
        log_path().display()
    );
    // SAFETY: Both `HSTRING`s own valid NUL-terminated UTF-16 for the whole call; `MessageBoxW`
    // copies the text before returning, and a null owner window is allowed.
    unsafe {
        let _ = MessageBoxW(
            None,
            &HSTRING::from(body),
            &HSTRING::from("LeanGet stopped"),
            MB_OK | MB_ICONERROR | MB_SYSTEMMODAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leanget_diag_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("nested").join("leanget.log")
    }

    fn cleanup(path: &Path) {
        let root = path.parent().and_then(Path::parent);
        if let Some(root) = root {
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn append_line_creates_parent_and_keeps_every_line() {
        let path = temp_log("append");
        append_line(&path, "first").expect("first line");
        append_line(&path, "second").expect("second line");

        let text = fs::read_to_string(&path).expect("read log");
        assert_eq!(text.lines().count(), 2, "one line per call: {text}");
        assert!(text.contains("first") && text.contains("second"));
        assert!(text.starts_with("20"), "timestamp prefix expected: {text}");
        cleanup(&path);
    }

    #[test]
    fn append_line_redacts_secrets_and_keeps_one_line() {
        let path = temp_log("redact");
        append_line(
            &path,
            "GET https://h/f.zip?token=SECRET-A&auth_token=SECRET-B\nforged line",
        )
        .expect("append");
        let text = fs::read_to_string(&path).expect("read log");
        assert_eq!(text.lines().count(), 1, "one line per call: {text}");
        assert!(!text.contains("SECRET"), "secret leaked: {text}");
        assert!(text.contains("token=***"), "{text}");
        assert!(text.contains("auth_token=***"), "{text}");
        cleanup(&path);
    }

    #[test]
    fn append_line_rotates_a_full_log_and_keeps_the_new_line() {
        let path = temp_log("rotate");
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, "x".repeat(MAX_LOG_BYTES as usize + 1)).expect("seed full log");

        append_line(&path, "after rotation").expect("append");

        let text = fs::read_to_string(&path).expect("read log");
        assert_eq!(text.lines().count(), 1, "fresh log after rotation: {text}");
        assert!(text.contains("after rotation"));
        assert!(
            path.with_extension("log.old").is_file(),
            "previous log kept as .old"
        );
        cleanup(&path);
    }
}

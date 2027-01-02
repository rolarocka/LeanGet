//! Best-effort startup and crash diagnostics for a console-less GUI build.
//!
//! The release profile combines `windows_subsystem = "windows"`, `panic = "abort"` and
//! `strip = true`: a panic leaves no console text, no crash dialog and no symbolised stack, so
//! the window simply disappears. [`note`] appends a timestamped line to `leanget.log` next to
//! the config (Portable Mode: `<exe>\data\`), and [`note_panic`] turns a panic during startup
//! into a message the user can actually see.
//!
//! The log is user-private (`%APPDATA%\LeanGet\`), never uploaded, and capped by rotation.

use std::fs;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SYSTEMMODAL, MessageBoxW};
use windows::core::HSTRING;

use crate::config::app_data_dir;
use crate::core::log_redact::redact_log_text;

/// Rotate once the log passes this size so a long-running session cannot grow it without bound.
const MAX_LOG_BYTES: u64 = 256 * 1024;

/// LG-R18-009: hard cap on one redacted log line, so a single pathological
/// message (e.g. a huge panic payload or URL) cannot dominate the rotated
/// log or force one giant write on a diagnostics hot path.
const MAX_LINE_BYTES: usize = 8 * 1024;

/// Marker appended when [`cap_line`] shortens a line.
const TRUNCATION_MARKER: &str = "…[truncated]";

/// LG-R18-007: bound on the cross-process lock wait in [`note`]. Diagnostics
/// are best-effort and sit on caller hot paths (including panic handling), so
/// a wedged peer instance must never block this process indefinitely: after
/// this timeout the line is written without the named mutex. The in-process
/// `LOG_LOCK` still serializes threads of this process, and the append
/// handle seeks to end-of-file per write, so the unlocked fallback can at
/// worst race a peer's rotation (the line then lands in the `.old` file,
/// never following a renamed path).
const CROSS_PROCESS_LOCK_TIMEOUT_MS: u32 = 2_000;

/// LG-R20-005: negative-cache window after a failed cross-process lock
/// acquisition (timeout or mutex-create failure). Without it every `note`
/// call — hot paths, retry loops, and the panic hook in particular — would
/// pay the full [`CROSS_PROCESS_LOCK_TIMEOUT_MS`] wait again while the peer
/// stays wedged. 10 s is long enough to cut that repeated stall, short
/// enough that a transiently busy peer does not lose cross-process
/// exclusion for a meaningful span: the first `note` after the window
/// retries acquisition, and success clears the stamp.
const LOCK_FAILURE_COOLDOWN_MS: u64 = 10_000;

/// Epoch-ms stamp (see [`epoch_ms_now`]) of the last failed cross-process
/// lock acquisition; `0` means "no recent failure" (never failed, or the
/// last acquisition succeeded and cleared it).
static LAST_LOCK_FAILURE_EPOCH_MS: AtomicU64 = AtomicU64::new(0);

fn epoch_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `true` while `now` is still inside the negative-cache window opened by a
/// failure at `failed_at_epoch_ms`. A backwards clock jump saturates to 0
/// elapsed, i.e. still inside the window — the safe direction for a cooldown.
fn lock_failure_cooldown_active(failed_at_epoch_ms: u64, now_epoch_ms: u64) -> bool {
    failed_at_epoch_ms != 0
        && now_epoch_ms.saturating_sub(failed_at_epoch_ms) < LOCK_FAILURE_COOLDOWN_MS
}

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

/// Caps a redacted line at [`MAX_LINE_BYTES`] bytes on a char boundary,
/// appending [`TRUNCATION_MARKER`] when shortened (LG-R18-009). The result
/// never exceeds the cap.
fn cap_line(text: &str) -> String {
    if text.len() <= MAX_LINE_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_LINE_BYTES - TRUNCATION_MARKER.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut capped = String::with_capacity(MAX_LINE_BYTES);
    capped.push_str(&text[..end]);
    capped.push_str(TRUNCATION_MARKER);
    capped
}

/// Pure rotation decision (LG-R18-009), factored out so the size gate is
/// testable without filesystem timing.
fn rotation_needed(len: u64) -> bool {
    len >= MAX_LOG_BYTES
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
    // LG-R18-007: cross-process exclusion across rotate+open+write. Acquired
    // after the in-process lock (fast path first) and held until the write
    // completes; on timeout the guard holds nothing and we append unlocked
    // (see CROSS_PROCESS_LOCK_TIMEOUT_MS).
    let _xproc_guard = acquire_cross_process_lock();
    append_line_with_lock_state(path, message, _xproc_guard.is_held())
}

/// The rotate/open/write tail of [`append_line`], factored on the
/// cross-process lock state so the unlocked fallback (LG-R20-004) is
/// testable without a contended named mutex.
fn append_line_with_lock_state(path: &Path, message: &str, lock_held: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    // LG-R18-008: refuse rotation of a reparse point *before* rotating — a
    // planted symlink/junction at the log path must neither be renamed into
    // `.old` nor followed. The link itself is unlinked (which never follows
    // it) so the append below creates a fresh regular file; if removal fails
    // (e.g. a junction needing directory removal), the handle-bound open
    // refuses the reparse point and the line is dropped instead of written
    // through the link. Residual: only the final component is bound this
    // way — a junction planted on a *parent* directory still redirects
    // `create_dir_all` and the open; the parent is our own `%APPDATA%` (or
    // `<exe>\data`) directory, so that needs write access to a user-private
    // app dir and is accepted/documented rather than re-verified per note.
    if path_is_reparse_or_symlink(path) {
        let _ = fs::remove_file(path);
    } else if lock_held {
        rotate_if_needed(path);
    }
    // LG-R20-004: when the cross-process guard is NOT held (lock timeout or
    // create failure), rotation is skipped entirely — a peer in another
    // process may be rotating concurrently, and renaming under it could
    // misdirect lines; rotation resumes on the next locked append. The
    // unlocked line is also composed into ONE buffer and written with a
    // single `write_all`, so a racing peer append cannot interleave
    // mid-line pieces. The locked path (rotate + `writeln!`) is unchanged.
    let mut file = open_append(path)?;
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
    if lock_held {
        writeln!(
            file,
            "{} {}",
            timestamp(),
            cap_line(&redact_log_text(message))
        )
    } else {
        let line = format!("{} {}\n", timestamp(), cap_line(&redact_log_text(message)));
        file.write_all(line.as_bytes())
    }
}

/// `true` when the final component of `path` itself (per `symlink_metadata`,
/// never following it) is a symlink or any other reparse point.
fn path_is_reparse_or_symlink(path: &Path) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let mut reparse = meta.file_type().is_symlink();
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                reparse |= meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            }
            reparse
        }
        Err(_) => false,
    }
}

/// Handle-bound append open: on Windows the verified no-reparse open from
/// `atomic_fs` (LG-R18-008); elsewhere a plain append open, as before.
#[cfg(windows)]
fn open_append(path: &Path) -> std::io::Result<fs::File> {
    crate::io::atomic_fs::open_append_no_reparse(path)
}

/// Handle-bound append open: on Windows the verified no-reparse open from
/// `atomic_fs` (LG-R18-008); elsewhere a plain append open, as before.
#[cfg(not(windows))]
fn open_append(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new().create(true).append(true).open(path)
}

/// Moves `leanget.log` to `leanget.log.old` once it reaches [`MAX_LOG_BYTES`].
///
/// Best-effort (LG-R18-009): every failure is swallowed and the caller
/// appends to the existing file anyway. Diagnostics must never drop a line
/// just because rotation failed (e.g. `.old` held open by a viewer or
/// indexer); the log then simply exceeds the cap until a later rotation
/// succeeds.
fn rotate_if_needed(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if !rotation_needed(meta.len()) {
        return;
    }
    let previous = path.with_extension("log.old");
    // Ignored as before: if `.old` cannot be removed (locked), the rename
    // still runs — `rename_with_retry` retries transient sharing errors
    // with backoff and replaces via the rename itself, and any remaining
    // failure falls through to append-anyway.
    let _ = fs::remove_file(&previous);
    let _ = crate::io::atomic_fs::rename_with_retry(path, &previous);
}

/// RAII guard for the `Local\LeanGetDiagLog` named mutex (LG-R18-007),
/// held across rotation, open and write so two LeanGet processes cannot
/// race a rotate against an append. `None` inside means "not acquired"
/// (create failed or the bounded wait timed out) and the append proceeds
/// unlocked rather than blocking the caller.
#[cfg(windows)]
type DiagMutexHandle = windows::Win32::Foundation::HANDLE;
#[cfg(not(windows))]
type DiagMutexHandle = ();

struct CrossProcessGuard {
    handle: Option<DiagMutexHandle>,
}

impl CrossProcessGuard {
    fn unlocked() -> Self {
        Self { handle: None }
    }

    /// `true` when this guard actually holds the named mutex (including the
    /// `WAIT_ABANDONED` case, which counts as acquired).
    fn is_held(&self) -> bool {
        self.handle.is_some()
    }
}

#[cfg(windows)]
impl Drop for CrossProcessGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::ReleaseMutex;
        if let Some(handle) = self.handle.take() {
            // SAFETY: `handle` is a valid mutex acquired on this thread
            // (`append_line` keeps the guard strictly on the calling stack,
            // never sending it across threads) and is released/closed exactly
            // once via `Option::take`.
            unsafe {
                let _ = ReleaseMutex(handle);
                let _ = CloseHandle(handle);
            }
        }
    }
}

#[cfg(windows)]
fn acquire_cross_process_lock() -> CrossProcessGuard {
    use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
    use windows::core::PCWSTR;

    // LG-R20-005: negative cache — while the cooldown from the last failed
    // acquisition is still running, skip the create+wait entirely and let
    // this append proceed unlocked instead of stalling the caller (the
    // panic hook included) for another full timeout.
    if lock_failure_cooldown_active(
        LAST_LOCK_FAILURE_EPOCH_MS.load(Ordering::Acquire),
        epoch_ms_now(),
    ) {
        return CrossProcessGuard::unlocked();
    }

    let name = HSTRING::from("Local\\LeanGetDiagLog");
    // SAFETY: `name` is a valid NUL-terminated UTF-16 string owned for the
    // call; no security attributes are needed for a same-user local mutex.
    let handle = match unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) } {
        Ok(handle) => handle,
        // Best-effort diagnostics: no mutex, proceed unlocked (the
        // in-process lock and append-anyway rotation still apply).
        Err(_) => {
            LAST_LOCK_FAILURE_EPOCH_MS.store(epoch_ms_now(), Ordering::Release);
            return CrossProcessGuard::unlocked();
        }
    };
    // SAFETY: `handle` is a valid mutex owned by this scope for the call.
    let waited = unsafe { WaitForSingleObject(handle, CROSS_PROCESS_LOCK_TIMEOUT_MS) };
    // WAIT_ABANDONED counts as acquired: a peer that died holding the mutex
    // left no partial state we depend on (rotation is idempotent-safe and
    // appends are whole lines), so refusing would stall diagnostics forever.
    if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
        // Success (abandoned counts as acquired): clear any failure stamp
        // so later appends take the normal locked path again.
        LAST_LOCK_FAILURE_EPOCH_MS.store(0, Ordering::Release);
        CrossProcessGuard {
            handle: Some(handle),
        }
    } else {
        // WAIT_TIMEOUT (peer busy > bound) or WAIT_FAILED: close and
        // proceed unlocked — see CROSS_PROCESS_LOCK_TIMEOUT_MS rationale.
        // SAFETY: `handle` is a valid mutex owned by this scope; closed once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
        }
        LAST_LOCK_FAILURE_EPOCH_MS.store(epoch_ms_now(), Ordering::Release);
        CrossProcessGuard::unlocked()
    }
}

#[cfg(not(windows))]
fn acquire_cross_process_lock() -> CrossProcessGuard {
    CrossProcessGuard::unlocked()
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

        append_line_with_lock_state(&path, "after rotation", true).expect("append");

        let text = fs::read_to_string(&path).expect("read log");
        assert_eq!(text.lines().count(), 1, "fresh log after rotation: {text}");
        assert!(text.contains("after rotation"));
        assert!(
            path.with_extension("log.old").is_file(),
            "previous log kept as .old"
        );
        cleanup(&path);
    }

    // LG-R18-009: the line cap is a pure function — byte-exact at the cap,
    // marker-terminated past it, and always on a char boundary.
    #[test]
    fn cap_line_leaves_short_lines_and_caps_long_ones_at_a_char_boundary() {
        assert_eq!(cap_line("short"), "short");
        let exact = "x".repeat(MAX_LINE_BYTES);
        assert_eq!(
            cap_line(&exact),
            exact,
            "a line already at the cap is untouched"
        );

        let long = "x".repeat(MAX_LINE_BYTES * 2);
        let capped = cap_line(&long);
        assert_eq!(capped.len(), MAX_LINE_BYTES);
        assert!(capped.ends_with(TRUNCATION_MARKER), "{capped:.40}…");

        // 3-byte chars: the cap point lands mid-char and must back off to a
        // boundary instead of producing invalid UTF-8 or overshooting.
        let wide = "…".repeat(MAX_LINE_BYTES);
        let capped_wide = cap_line(&wide);
        assert!(
            capped_wide.len() <= MAX_LINE_BYTES,
            "capped length {} exceeds cap",
            capped_wide.len()
        );
        assert!(capped_wide.ends_with(TRUNCATION_MARKER));
        assert!(
            capped_wide[..capped_wide.len() - TRUNCATION_MARKER.len()]
                .chars()
                .all(|c| c == '…'),
            "surviving prefix must be whole chars"
        );
    }

    #[test]
    fn rotation_needed_only_at_the_cap() {
        assert!(!rotation_needed(0));
        assert!(!rotation_needed(MAX_LOG_BYTES - 1));
        assert!(rotation_needed(MAX_LOG_BYTES));
        assert!(rotation_needed(MAX_LOG_BYTES + 1));
    }

    // LG-R18-009: a failed rotation (here `.old` is a directory, so removal
    // and rename both fail) must not drop the line — append anyway to the
    // existing over-cap log.
    #[test]
    fn append_line_appends_anyway_when_rotation_fails() {
        let path = temp_log("rotate_fail");
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let seed = "x".repeat(MAX_LOG_BYTES as usize + 1);
        fs::write(&path, &seed).expect("seed full log");
        let previous = path.with_extension("log.old");
        fs::create_dir_all(&previous).expect("plant .old as directory");

        append_line_with_lock_state(&path, "despite rotation failure", true)
            .expect("append anyway");

        let text = fs::read_to_string(&path).expect("read log");
        assert!(
            text.starts_with(&seed),
            "over-cap log kept when rotation fails"
        );
        assert!(text.contains("despite rotation failure"), "{text:.80}…");
        cleanup(&path);
    }

    // LG-R20-004: without the cross-process guard the append is append-only
    // — an over-cap log is NOT rotated (a peer may be rotating concurrently)
    // and the new line still lands intact at the end of the existing file.
    #[test]
    fn append_line_unlocked_skips_rotation_and_appends() {
        let path = temp_log("unlocked_no_rotate");
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let seed = "x".repeat(MAX_LOG_BYTES as usize + 1);
        fs::write(&path, &seed).expect("seed full log");

        append_line_with_lock_state(&path, "unlocked line", false).expect("append");

        let text = fs::read_to_string(&path).expect("read log");
        assert!(text.starts_with(&seed), "over-cap log kept when unlocked");
        assert!(
            text.ends_with("unlocked line\n"),
            "line appended whole: {text:.40}…"
        );
        assert!(
            !path.with_extension("log.old").exists(),
            "unlocked append must not rotate"
        );
        cleanup(&path);
    }

    // LG-R20-005: the negative-cache window is 10 s from the failure stamp,
    // inactive with no stamp, and a backwards clock stays inside it.
    #[test]
    fn lock_failure_cooldown_window_boundaries() {
        assert_eq!(LOCK_FAILURE_COOLDOWN_MS, 10_000);
        assert!(!lock_failure_cooldown_active(0, 5_000));
        assert!(lock_failure_cooldown_active(1_000, 1_000));
        assert!(lock_failure_cooldown_active(1_000, 1_000 + 9_999));
        assert!(!lock_failure_cooldown_active(1_000, 1_000 + 10_000));
        assert!(!lock_failure_cooldown_active(1_000, 1_000 + 60_000));
        assert!(lock_failure_cooldown_active(1_000, 500));
    }

    // LG-R20-004: the unlocked path composes one buffer (timestamp + capped
    // redacted text + newline) — asserted here as the exact line shape the
    // single `write_all` emits, independent of filesystem timing.
    #[test]
    fn append_line_unlocked_writes_one_complete_line() {
        let path = temp_log("unlocked_line");
        append_line_with_lock_state(&path, "hello", false).expect("append");
        let text = fs::read_to_string(&path).expect("read log");
        assert_eq!(text.lines().count(), 1, "one line: {text}");
        assert!(text.ends_with(" hello\n"), "complete line: {text}");
        cleanup(&path);
    }

    // LG-R18-008: a symlink planted at the log path is unlinked (never
    // followed, never rotated into `.old`); the victim target is untouched
    // and the line lands in a fresh regular file.
    #[cfg(windows)]
    #[test]
    fn append_line_refuses_a_planted_symlink_log() {
        let path = temp_log("link");
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let victim = path.parent().expect("parent").join("victim.txt");
        fs::write(&victim, "victim").expect("seed victim");
        std::os::windows::fs::symlink_file(&victim, &path).expect("plant symlink at log path");

        append_line(&path, "must not reach victim").expect("append");

        assert_eq!(
            fs::read_to_string(&victim).expect("read victim"),
            "victim",
            "append must never write through the planted symlink"
        );
        let meta = fs::symlink_metadata(&path).expect("log metadata");
        assert!(
            !meta.file_type().is_symlink(),
            "the planted link must be replaced by a regular file"
        );
        assert!(
            fs::read_to_string(&path)
                .expect("read log")
                .contains("must not reach victim")
        );
        assert!(
            !path.with_extension("log.old").exists(),
            "a reparse-point log must not be rotated into .old"
        );
        cleanup(&path);
    }
}

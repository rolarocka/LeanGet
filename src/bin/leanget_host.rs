#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MAX_MESSAGE_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
/// Prefix of this user's IPC pipe; the live name is read from the discovery file.
const PIPE_NAME_PREFIX: &str = r"\\.\pipe\LeanGet.IPC.";
/// First probe of an already-published pipe (warm start).
const INITIAL_PROBE_TIMEOUT_SECS: u64 = 3;
/// Discovery loop after launching LeanGet.
const DISCOVERY_TIMEOUT_SECS: u64 = 8;
/// Must exceed LeanGet's own startup-hold window (10 s) and stay below the extension's timeout.
const PIPE_EXCHANGE_TIMEOUT_SECS: u64 = 15;
/// Worst case one forward attempt can wait. `NATIVE_TIMEOUT_MS` in `extension/background.js`
/// must stay above this total (enforced by `extension/timeout.test.js` and
/// `worst_case_host_budget_stays_below_the_extension_timeout`). Test-only because the runtime
/// path uses the three named budgets directly.
#[cfg(test)]
const WORST_CASE_BUDGET_SECS: u64 =
    INITIAL_PROBE_TIMEOUT_SECS + DISCOVERY_TIMEOUT_SECS + PIPE_EXCHANGE_TIMEOUT_SECS;

const PIPE_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(PIPE_EXCHANGE_TIMEOUT_SECS);

/// Why a forward attempt did not produce a response.
#[derive(Debug)]
enum ForwardError {
    /// No server is listening yet (or the pipe name is not published): safe to launch/retry.
    NotRunning(String),
    /// We connected, but the server is not trustworthy or the exchange failed: retrying is futile.
    Fatal(String),
}

impl ForwardError {
    fn into_message(self) -> String {
        match self {
            ForwardError::NotRunning(message) | ForwardError::Fatal(message) => message,
        }
    }
}

/// What the discovery loop should do with one forward attempt.
#[derive(Debug)]
enum ProbeOutcome {
    Done(String),
    Retry,
    Abort(String),
}

fn classify_probe(result: Result<String, ForwardError>) -> ProbeOutcome {
    match result {
        Ok(response) => ProbeOutcome::Done(response),
        Err(ForwardError::NotRunning(_)) => ProbeOutcome::Retry,
        Err(ForwardError::Fatal(message)) => ProbeOutcome::Abort(message),
    }
}

fn main() {
    if let Err(err) = run() {
        let escaped = escape_json_str(&err);
        let payload = format!(r#"{{"ok":false,"error":"{escaped}"}}"#);
        let _ = write_native_message(payload.as_bytes());
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut stdin = std::io::stdin().lock();
    let payload = read_native_message(&mut stdin)?;
    // Chrome Native Messaging sends compact JSON, so an unescaped line break can only be a
    // framing attack against the newline-delimited LeanGet pipe.
    if payload_has_line_break(&payload) {
        return Err("native message contains an unescaped line break".to_string());
    }
    let response = forward_with_discovery(&payload).map_err(ForwardError::into_message)?;
    write_native_message(response.as_bytes())
}

fn payload_has_line_break(payload: &[u8]) -> bool {
    payload.iter().any(|byte| matches!(byte, b'\n' | b'\r'))
}

fn read_native_message(reader: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .map_err(|e| format!("failed to read stdin length prefix: {e}"))?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(format!("invalid native message length: {len}"));
    }

    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| format!("failed to read stdin payload: {e}"))?;
    Ok(payload)
}

fn write_native_message(payload: &[u8]) -> Result<(), String> {
    let len = u32::try_from(payload.len()).map_err(|_| "response too large".to_string())?;
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(&len.to_le_bytes())
        .map_err(|e| format!("failed to write stdout length: {e}"))?;
    stdout
        .write_all(payload)
        .map_err(|e| format!("failed to write stdout payload: {e}"))?;
    stdout
        .flush()
        .map_err(|e| format!("failed to flush stdout: {e}"))?;
    Ok(())
}

/// Reads the pipe name that LeanGet published for this user. The file lives under
/// `%LOCALAPPDATA%`, which is ACL-protected per user, so another local user cannot point the
/// host at their own pipe.
fn published_pipe_name() -> Option<String> {
    // Fail closed without LOCALAPPDATA (mirror of the app): never read a
    // predictable discovery file from shared temp.
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())?;
    let path = base.join("LeanGet").join("ipc-pipe");
    use std::io::Read as _;
    let mut buf = Vec::new();
    let mut file = std::fs::File::open(&path).ok()?;
    (&mut file).take(4097).read_to_end(&mut buf).ok()?;
    if buf.len() > 4096 {
        return None;
    }
    let raw = String::from_utf8(buf).ok()?;
    let name = raw.trim();
    valid_pipe_name(name).then(|| name.to_string())
}

fn valid_pipe_name(name: &str) -> bool {
    // Mirror of `leanget::io::ipc::valid_pipe_name`: only the 32-hex-digit GUID shape the
    // app publishes (LG-021) is accepted.
    name.strip_prefix(PIPE_NAME_PREFIX).is_some_and(|suffix| {
        suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// Normalized form for process-image comparison (LG-010): no extended-length
/// prefix, forward slashes folded to backslashes, case folded.
fn normalize_image_path(path: &str) -> String {
    let trimmed = path.trim();
    // Extended-length prefixes: `\\?\UNC\server\share` denotes the plain
    // UNC path `\\server\share`; a plain `\\?\` prefix is simply dropped.
    let without_prefix = if trimmed.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(r"\\?\UNC\")) {
        format!(r"\\{}", &trimmed[8..])
    } else {
        trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed).to_string()
    };
    without_prefix.replace('/', "\\").to_ascii_lowercase()
}

/// Production check (LG-010): the serving process image must be exactly the
/// expected executable (the `leanget.exe` beside this host). A same-name binary
/// in another directory, or a `leanget-*.exe` lookalike beside it, is rejected.
fn pipe_image_matches_expected(image_path: &str, expected: &Path) -> bool {
    normalize_image_path(image_path) == normalize_image_path(&expected.to_string_lossy())
}

/// Full gate used by `verify_pipe_server` (LG-021/LG-010). Outside tests the
/// exact-path check above is the only way in; the `leanget-<hash>.exe` basename
/// shape is accepted only under `cfg(test)` (the cargo test harness binary).
#[allow(unreachable_code, clippy::needless_bool)] // cfg(test) block below changes the result; newer clippy misses it
fn pipe_server_image_is_leanget(image_path: &str, expected: &Path) -> bool {
    if pipe_image_matches_expected(image_path, expected) {
        return true;
    }
    #[cfg(test)]
    {
        let base = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
        let lower = base.to_ascii_lowercase();
        lower == "leanget.exe"
            || (lower.starts_with("leanget-") && lower.ends_with(".exe") && lower.len() > "leanget-.exe".len())
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Connects to the published pipe, launching LeanGet if no instance is running yet. Only a
/// `NotRunning` outcome triggers the launch/retry path; a `Fatal` outcome (bad server identity or
/// a failed exchange after connecting) is reported straight back to the browser.
fn forward_with_discovery(payload: &[u8]) -> Result<String, ForwardError> {
    if let Some(name) = published_pipe_name() {
        match classify_probe(forward_to_pipe(
            &name,
            payload,
            Duration::from_secs(INITIAL_PROBE_TIMEOUT_SECS),
            false,
        )) {
            ProbeOutcome::Done(response) => return Ok(response),
            ProbeOutcome::Abort(message) => return Err(ForwardError::Fatal(message)),
            ProbeOutcome::Retry => {}
        }
    }

    launch_leanget_if_needed().map_err(ForwardError::Fatal)?;
    let deadline = Instant::now() + Duration::from_secs(DISCOVERY_TIMEOUT_SECS);
    loop {
        if let Some(name) = published_pipe_name() {
            match classify_probe(forward_to_pipe(
                &name,
                payload,
                Duration::from_millis(300),
                true,
            )) {
                ProbeOutcome::Done(response) => return Ok(response),
                ProbeOutcome::Abort(message) => return Err(ForwardError::Fatal(message)),
                ProbeOutcome::Retry => {}
            }
        }
        if Instant::now() >= deadline {
            return Err(ForwardError::NotRunning(
                "LeanGet did not publish an IPC pipe".to_string(),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Rejects a pipe served by another user's process before any payload bytes are written.
fn verify_pipe_server(pipe: &std::fs::File) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: the handle was opened by this function and is owned by the guard.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn token_user_sid(token: HANDLE) -> Result<Vec<u8>, String> {
        // SAFETY: the buffer is sized from the API's own length query and outlives the SID read.
        unsafe {
            let mut needed = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
            if needed == 0 {
                return Err("cannot size the token user SID".to_string());
            }
            let mut buffer = vec![0u8; needed as usize];
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
            .map_err(|e| format!("cannot read the token user SID: {e}"))?;
            if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
                return Err("token user SID buffer too small".to_string());
            }
            Ok(buffer)
        }
    }

    // SAFETY: every HANDLE is owned by an `Owned` guard; the SID buffers outlive the comparison.
    unsafe {
        let mut server_pid = 0u32;
        GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle() as *mut _), &mut server_pid)
            .map_err(|e| format!("cannot identify the pipe server process: {e}"))?;
        let process = Owned(
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, server_pid)
                .map_err(|e| format!("cannot open the pipe server process: {e}"))?,
        );

        let mut raw_token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut raw_token)
            .map_err(|e| format!("cannot open the pipe server token: {e}"))?;
        let server_token = Owned(raw_token);
        let server_sid_buffer = token_user_sid(server_token.0)?;

        let mut own_raw_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own_raw_token)
            .map_err(|e| format!("cannot open our own token: {e}"))?;
        let own_token = Owned(own_raw_token);
        let own_sid_buffer = token_user_sid(own_token.0)?;

        let server_sid = server_sid_buffer
            .as_ptr()
            .cast::<TOKEN_USER>()
            .read_unaligned()
            .User
            .Sid;
        let own_sid = own_sid_buffer
            .as_ptr()
            .cast::<TOKEN_USER>()
            .read_unaligned()
            .User
            .Sid;
        EqualSid(server_sid, own_sid)
            .map_err(|_| "the IPC pipe is served by a different user".to_string())?;

        // LG-021: same user is not enough — the serving process must be LeanGet itself, or
        // a same-user squatter that pre-created the pipe would receive forwarded payloads
        // (cookies included). Checked before any payload byte is written.
        use windows::Win32::System::Threading::{
            PROCESS_NAME_FORMAT, QueryFullProcessImageNameW,
        };
        use windows::core::PWSTR;
        let mut buffer = vec![0u16; 1024];
        // SAFETY: the buffer outlives the call; `len` is in/out (capacity in,
        // written chars out) and is re-initialized on every retry iteration.
        let full = loop {
            let mut len = buffer.len() as u32;
            match QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buffer.as_mut_ptr()),
                &mut len,
            ) {
                Ok(()) => {
                    break match buffer.get(..len as usize) {
                        Some(slice) => String::from_utf16_lossy(slice),
                        None => {
                            return Err(
                                "pipe server image path length out of bounds".to_string()
                            )
                        }
                    }
                }
                Err(e) => {
                    // Too-long image path: grow to the reported size (bounded) and retry.
                    // Only on the documented insufficient-buffer error.
                    if (len as usize) >= buffer.len()
                        && e.code()
                            == windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER.to_hresult()
                        && buffer.len() < 32768
                    {
                        buffer.resize(((len as usize) + 1).min(32768), 0);
                    } else {
                        return Err(format!("cannot identify the pipe server image: {e}"));
                    }
                }
            }
        };
        // LG-010: the serving image must be exactly the 'leanget.exe' beside this
        // native host — a same-user 'leanget-*.exe' lookalike receives nothing.
        let expected = sibling_leanget_exe()
            .ok_or_else(|| "could not locate leanget.exe beside the native host".to_string())?;
        if !pipe_server_image_is_leanget(&full, &expected) {
            return Err(format!(
                "the IPC pipe is not served by LeanGet (process image: {full})"
            ));
        }
    }
    Ok(())
}

/// Mirror of `src/io/ipc.rs::validate_response_line`: the framing newline
/// is not payload, so exactly `MAX_RESPONSE_BYTES` of payload plus `\n` is
/// valid while one more payload byte (or a missing newline at the cap) is
/// not (LG-012).
fn validate_pipe_response(line: &str) -> Result<String, String> {
    let Some(payload) = line.strip_suffix('\n') else {
        return Err("response from LeanGet exceeds the size cap".to_string());
    };
    if payload.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("response from LeanGet exceeds the size cap".to_string());
    }
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err("empty response from LeanGet".to_string());
    }
    Ok(trimmed.to_string())
}

fn forward_to_pipe(
    pipe_name: &str,
    payload: &[u8],
    open_timeout: Duration,
    retry_not_found: bool,
) -> Result<String, ForwardError> {
    let mut pipe = open_pipe_with_retry(pipe_name, open_timeout, retry_not_found)?;
    verify_pipe_server(&pipe).map_err(ForwardError::Fatal)?;

    // Blocking pipe I/O has no timeout in std: bound the whole exchange so a wedged LeanGet can
    // never leave the browser extension waiting forever (the process exits right after).
    let payload = payload.to_vec();
    run_with_timeout(PIPE_EXCHANGE_TIMEOUT, move || {
        pipe.write_all(&payload)
            .map_err(|e| format!("pipe write failed: {e}"))?;
        pipe.write_all(b"\n")
            .map_err(|e| format!("pipe newline write failed: {e}"))?;
        pipe.flush()
            .map_err(|e| format!("pipe flush failed: {e}"))?;

        // Read one byte past the payload cap so a response of exactly
        // MAX_RESPONSE_BYTES plus its framing newline fits whole; anything
        // longer is then rejected by `validate_pipe_response` (LG-012).
        let mut reader = BufReader::new(pipe.take(MAX_RESPONSE_BYTES + 1));
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("pipe read failed: {e}"))?;
        validate_pipe_response(&line)
    })
    .map_err(ForwardError::Fatal)
}

/// Runs `work` on a helper thread and waits at most `timeout` for its result.
fn run_with_timeout<T: Send + 'static>(
    timeout: Duration,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("leanget-host-io".to_string())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|e| format!("failed to start pipe worker: {e}"))?;
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => Err("timed out waiting for LeanGet to answer".to_string()),
    }
}

/// Opens the pipe, retrying while it is busy. On the initial probe (`retry_not_found == false`) a
/// missing pipe is reported immediately as `NotRunning` instead of waiting out the timeout; after
/// launching LeanGet, the pipe may simply not exist yet, so that case keeps retrying.
fn open_pipe_with_retry(
    pipe_name: &str,
    timeout: Duration,
    retry_not_found: bool,
) -> Result<std::fs::File, ForwardError> {
    let deadline = Instant::now() + timeout;
    loop {
        match OpenOptions::new().read(true).write(true).open(pipe_name) {
            Ok(file) => return Ok(file),
            Err(err) => {
                let not_found = err.raw_os_error() == Some(2);
                if !retry_not_found && not_found {
                    return Err(ForwardError::NotRunning(format!(
                        "could not connect to {pipe_name}: {err}"
                    )));
                }
                if Instant::now() >= deadline {
                    return Err(ForwardError::NotRunning(format!(
                        "could not connect to {pipe_name}: {err}"
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn launch_leanget_if_needed() -> Result<(), String> {
    let exe = sibling_leanget_exe().ok_or_else(|| "could not locate leanget.exe".to_string())?;
    if !exe.exists() {
        return Err(format!("leanget.exe not found at {}", exe.display()));
    }

    Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch leanget.exe: {e}"))?;
    Ok(())
}

fn sibling_leanget_exe() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    let dir = current.parent()?;
    Some(dir.join("leanget.exe"))
}

fn escape_json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r#"\\"#),
            '\n' => out.push_str(r#"\n"#),
            '\r' => out.push_str(r#"\r"#),
            '\t' => out.push_str(r#"\t"#),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// The extension's `NATIVE_TIMEOUT_MS`, parsed from the file the browser actually loads so
    /// the host budget cannot silently outgrow the browser's wait (P3-1).
    fn extension_native_timeout() -> Duration {
        const BACKGROUND_JS: &str = include_str!("../../extension/background.js");
        let millis = BACKGROUND_JS
            .lines()
            .find_map(|line| line.trim().strip_prefix("const NATIVE_TIMEOUT_MS = "))
            .and_then(|value| value.trim_end_matches(';').trim().parse::<u64>().ok())
            .expect("background.js must keep NATIVE_TIMEOUT_MS as a plain millisecond constant");
        Duration::from_millis(millis)
    }

    #[test]
    fn response_line_boundary_exactly_at_cap_is_valid() {
        let cap = MAX_RESPONSE_BYTES as usize;
        let at_cap = format!("{}\n", "a".repeat(cap));
        let validated = validate_pipe_response(&at_cap).expect("exactly cap payload + newline");
        assert_eq!(validated.len(), cap);
        let over_cap = format!("{}\n", "a".repeat(cap + 1));
        assert!(
            validate_pipe_response(&over_cap).is_err(),
            "cap + 1 payload bytes must be rejected"
        );
        let no_newline_at_cap = "a".repeat(cap + 1);
        assert!(
            validate_pipe_response(&no_newline_at_cap).is_err(),
            "a capped read without its framing newline must be rejected"
        );
        assert!(validate_pipe_response("\n").is_err(), "empty payload rejected");
    }

    #[test]
    fn worst_case_host_budget_stays_below_the_extension_timeout() {
        let budget = Duration::from_secs(WORST_CASE_BUDGET_SECS);
        assert!(
            budget < extension_native_timeout(),
            "host worst case {budget:?} must stay below the extension timeout"
        );
        // LeanGet only answers once its IPC handler is ready (HANDLER_READY_TIMEOUT = 10 s in
        // src/io/ipc.rs); a shorter exchange would fail a cold start that is still coming up.
        assert!(PIPE_EXCHANGE_TIMEOUT > Duration::from_secs(10));
    }

    #[test]
    fn rejects_foreign_or_malformed_pipe_names() {
        assert!(valid_pipe_name(
            r"\\.\pipe\LeanGet.IPC.0123456789abcdef0123456789abcdef"
        ));
        assert!(!valid_pipe_name(r"\\.\pipe\LeanGet.IPC.0123456789abcdef"));
        assert!(!valid_pipe_name(r"\\.\pipe\Evil"));
        assert!(!valid_pipe_name(r"\\.\pipe\LeanGet.IPC."));
        assert!(!valid_pipe_name(r"\\.\pipe\LeanGet.IPC.abc\n"));
        assert!(pipe_server_image_is_leanget("leanget.exe", Path::new(r"C:\app\leanget.exe")));
        assert!(!pipe_server_image_is_leanget("evil.exe", Path::new(r"C:\app\leanget.exe")));
        // LG-010 production path: exact sibling path only.
        assert!(pipe_image_matches_expected(
            r"C:\LeanGet\leanget.exe",
            Path::new(r"c:/leanget/leanget.exe")
        ));
        assert!(pipe_image_matches_expected(
            r"\\?\UNC\Server\Share\LeanGet\leanget.exe",
            Path::new(r"\\Server\Share\LeanGet\leanget.exe")
        ), "extended-length UNC prefix must normalize to the plain UNC path");
        assert!(
            !pipe_image_matches_expected(r"C:\Temp\leanget.exe", Path::new(r"C:\LeanGet\leanget.exe")),
            "same basename in another directory must not pass"
        );
        assert!(
            !pipe_image_matches_expected(
                r"C:\LeanGet\leanget-host.exe",
                Path::new(r"C:\LeanGet\leanget.exe")
            ),
            "the native host's own image must not pass as the server"
        );
    }

    #[test]
    fn native_message_framing_round_trip() {
        let body = br#"{"cmd":"ping"}"#;
        let mut framed = Vec::new();
        framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
        framed.extend_from_slice(body);

        let mut cursor = Cursor::new(framed);
        let parsed = read_native_message(&mut cursor).expect("read framed");
        assert_eq!(parsed, body);
    }

    #[test]
    fn rejects_oversized_or_zero_length_messages() {
        let mut zero = Cursor::new(0u32.to_le_bytes());
        assert!(read_native_message(&mut zero).is_err());

        let mut huge = Cursor::new((MAX_MESSAGE_BYTES as u32 + 1).to_le_bytes());
        assert!(read_native_message(&mut huge).is_err());
    }

    #[test]
    fn stalled_work_times_out_instead_of_hanging() {
        let started = Instant::now();
        let result: Result<u8, String> = run_with_timeout(Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_secs(5));
            Ok(1)
        });
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn finished_work_returns_its_result() {
        let result: Result<u8, String> = run_with_timeout(Duration::from_secs(5), || Ok(7));
        assert_eq!(result, Ok(7));
    }

    #[test]
    fn escapes_json_error_safely() {
        assert_eq!(
            escape_json_str("bad \"path\" C:\\temp\nline"),
            r#"bad \"path\" C:\\temp\nline"#
        );
    }

    #[test]
    fn fatal_bridge_errors_abort_while_not_running_falls_back() {
        // A server that verified the wrong user or a failed exchange must not be retried.
        let fatal = classify_probe(Err(ForwardError::Fatal("bad pipe owner".to_string())));
        assert!(
            matches!(fatal, ProbeOutcome::Abort(ref message) if message == "bad pipe owner"),
            "{fatal:?}"
        );
        // A missing pipe is the only case that may launch/retry LeanGet.
        let not_running = classify_probe(Err(ForwardError::NotRunning(
            "pipe not published".to_string(),
        )));
        assert!(matches!(not_running, ProbeOutcome::Retry), "{not_running:?}");
        // A normal response ends the discovery loop.
        let done = classify_probe(Ok("{\"ok\":true}".to_string()));
        assert!(
            matches!(done, ProbeOutcome::Done(ref response) if response.contains("\"ok\":true")),
            "{done:?}"
        );
    }

    #[test]
    fn forward_error_messages_keep_their_detail() {
        assert_eq!(
            ForwardError::NotRunning("missing".to_string()).into_message(),
            "missing"
        );
        assert_eq!(
            ForwardError::Fatal("malformed".to_string()).into_message(),
            "malformed"
        );
    }

    #[test]
    fn payloads_with_raw_line_breaks_are_rejected() {
        assert!(!payload_has_line_break(br#"{"cmd":"ping"}"#));
        assert!(payload_has_line_break(b"{\"cmd\":\"ping\"}\n"));
        assert!(payload_has_line_break(b"{\"cmd\":\"ping\"}\r\n"));
    }
}

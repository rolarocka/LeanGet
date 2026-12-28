#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

// RB-13: shared with the app library (src/io/ipc.rs) so the pipe-name and
// process-image trust checks cannot drift between the two executables.
#[path = "../io/ipc_trust.rs"]
mod ipc_trust;

use ipc_trust::{ResponseLineError, valid_pipe_name};

const MAX_MESSAGE_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_BYTES: u64 = ipc_trust::MAX_PIPE_RESPONSE_BYTES as u64;
/// First probe of an already-published pipe (warm start).
const INITIAL_PROBE_TIMEOUT_SECS: u64 = 3;
/// Discovery loop after launching LeanGet.
const DISCOVERY_TIMEOUT_SECS: u64 = 8;
/// Must exceed LeanGet's own startup-hold window (10 s) and stay below the extension's timeout.
const PIPE_EXCHANGE_TIMEOUT_SECS: u64 = 15;
/// Worst case one forward attempt can wait: the sum of the three stage budgets
/// (initial probe + discovery + pipe exchange = 26 s). Per-attempt overshoot past a stage
/// deadline (the 50 ms poll sleeps, a final attempt finishing just past its deadline, the
/// 300 ms discovery attempts) stays well under 1 s and is absorbed by the 4 s margin to the
/// extension's 30 s timeout, so it is not added as a separate term here. `NATIVE_TIMEOUT_MS`
/// in `extension/background.js` must stay above this total (enforced by
/// `extension/timeout.test.js` and `worst_case_host_budget_stays_below_the_extension_timeout`).
/// Test-only because the runtime path uses the three named budgets directly.
#[cfg(test)]
const WORST_CASE_BUDGET_SECS: u64 =
    INITIAL_PROBE_TIMEOUT_SECS + DISCOVERY_TIMEOUT_SECS + PIPE_EXCHANGE_TIMEOUT_SECS;

const PIPE_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(PIPE_EXCHANGE_TIMEOUT_SECS);

/// Why a forward attempt did not produce a response.
#[derive(Debug)]
enum ForwardError {
    /// No server is listening yet (or the pipe name is not published): safe to launch/retry.
    NotRunning(String),
    /// The pipe exists or opening it failed with a non-not-found OS error (e.g. access denied
    /// or persistently busy): do not spawn a duplicate LeanGet instance.
    ConnectFailed(String),
    /// We connected, but the server is not trustworthy or the exchange failed: retrying is futile.
    Fatal(String),
}

impl ForwardError {
    fn into_message(self) -> String {
        match self {
            ForwardError::NotRunning(message)
            | ForwardError::ConnectFailed(message)
            | ForwardError::Fatal(message) => message,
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
        Err(ForwardError::ConnectFailed(message) | ForwardError::Fatal(message)) => {
            ProbeOutcome::Abort(message)
        }
    }
}

fn is_pipe_not_found(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(2) | Some(3))
}

fn classify_open_error(pipe_name: &str, err: &std::io::Error) -> ForwardError {
    let message = format!("could not connect to {pipe_name}: {err}");
    if is_pipe_not_found(err) {
        ForwardError::NotRunning(message)
    } else {
        ForwardError::ConnectFailed(message)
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
    // Read deadline: Chrome writes the whole message at once; a trickling
    // or wedged stdin must not hang the host (and the extension) forever.
    let payload = run_with_timeout(Duration::from_secs(5), move || {
        let mut stdin = std::io::stdin().lock();
        read_native_message(&mut stdin)
    })
    .map_err(|err| format!("failed to read native message: {err}"))?;
    // Chrome Native Messaging sends compact JSON, so an unescaped line break can only be a
    // framing attack against the newline-delimited LeanGet pipe.
    if payload_has_line_break(&payload) {
        return Err("native message contains an unescaped line break".to_string());
    }
    // F3: defense in depth before forwarding (the length cap already ran in
    // `read_native_message`): only a JSON object may reach the pipe.
    if !payload_is_json_object(&payload) {
        return Err("native message is not a JSON object".to_string());
    }
    let response = forward_with_discovery(&payload).map_err(ForwardError::into_message)?;
    write_native_message(response.as_bytes())
}

fn payload_has_line_break(payload: &[u8]) -> bool {
    payload.iter().any(|byte| matches!(byte, b'\n' | b'\r'))
}

/// F3: the trimmed payload must parse as a JSON object before it is forwarded.
fn payload_is_json_object(payload: &[u8]) -> bool {
    let is_space = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
    let start = payload
        .iter()
        .position(|b| !is_space(b))
        .unwrap_or(payload.len());
    let end = payload
        .iter()
        .rposition(|b| !is_space(b))
        .map(|index| index + 1)
        .unwrap_or(start);
    serde_json::from_slice::<serde_json::Value>(&payload[start..end])
        .is_ok_and(|value| value.is_object())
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
    if payload.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("response too large".to_string());
    }
    let payload = payload.to_vec();
    // Write deadline: a browser that stopped reading must not pin the host.
    run_with_timeout(Duration::from_secs(5), move || {
        let len = u32::try_from(payload.len()).map_err(|_| "response too large".to_string())?;
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(&len.to_le_bytes())
            .map_err(|e| format!("failed to write stdout length: {e}"))?;
        stdout
            .write_all(&payload)
            .map_err(|e| format!("failed to write stdout payload: {e}"))?;
        stdout
            .flush()
            .map_err(|e| format!("failed to flush stdout: {e}"))?;
        Ok(())
    })
}

/// Reads the pipe name that LeanGet published for this user. The file lives under
/// `%LOCALAPPDATA%`, which is ACL-protected per user, and is opened without following
/// reparse points while verifying the open handle's owner SID (LG-004).
fn published_pipe_name() -> Option<String> {
    // Fail closed without LOCALAPPDATA (mirror of the app): never read a
    // predictable discovery file from shared temp.
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())?;
    let path = base.join("LeanGet").join("ipc-pipe");
    let raw = ipc_trust::read_discovery_file_safe(&path, 4096)?;
    // LG-R17-002: v2 claims carry pid=/start= lines under the pipe name;
    // the host only needs the line-1 name (stale judgment stays in the app).
    ipc_trust::parse_discovery_content(&raw)
        .filter(|claim| valid_pipe_name(&claim.pipe_name))
        .map(|claim| claim.pipe_name)
}

/// F8a: retries `probe` within `budget` while it reports `NotRunning` (no published name or
/// pipe not found yet). Each attempt receives the remaining budget, so a busy pipe waits out
/// the rest of the initial-probe budget inside that one attempt (the pre-F8a semantics of the
/// single 3 s `open_pipe_with_retry` call) instead of classifying `ConnectFailed` after a
/// short fixed slice. The first success, `ConnectFailed` or `Fatal` ends the loop at once,
/// so only a budget-expired `NotRunning` may trigger a launch by the caller.
fn probe_initial_within_budget<F>(budget: Duration, mut probe: F) -> ProbeOutcome
where
    F: FnMut(Duration) -> Result<String, ForwardError>,
{
    let deadline = Instant::now() + budget;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return ProbeOutcome::Retry;
        }
        match classify_probe(probe(remaining)) {
            outcome @ (ProbeOutcome::Done(_) | ProbeOutcome::Abort(_)) => return outcome,
            ProbeOutcome::Retry => {
                if Instant::now() >= deadline {
                    return ProbeOutcome::Retry;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Connects to the published pipe, launching LeanGet if no instance is running yet. Only a
/// budget-expired `NotRunning` outcome triggers the launch/retry path; a `Fatal` outcome (bad
/// server identity or a failed exchange after connecting) is reported straight back to the browser.
fn forward_with_discovery(payload: &[u8]) -> Result<String, ForwardError> {
    // Overall budget across probe + discovery + exchange, so a late
    // discovery attempt cannot stack a full exchange past the extension's
    // timeout on top of already-spent stage budgets.
    let overall_deadline = Instant::now()
        + Duration::from_secs(
            INITIAL_PROBE_TIMEOUT_SECS + DISCOVERY_TIMEOUT_SECS + PIPE_EXCHANGE_TIMEOUT_SECS,
        );
    // F8a: a transient listener gap (name published but pipe not bound yet, or the name
    // appearing a moment later) must not spawn a spurious leanget.exe that then pops
    // ShowMain. Probe within the existing initial-probe budget first; each attempt gets the
    // remaining budget as its open timeout, so a pipe that stays busy (another exchange in
    // flight) waits out the budget inside that attempt before any ConnectFailed verdict.
    // The no-name path returns NotRunning immediately and the budget loop re-reads the
    // discovery file after its poll sleep. A ConnectFailed or Fatal classification aborts
    // immediately and never launches (unchanged).
    match probe_initial_within_budget(
        Duration::from_secs(INITIAL_PROBE_TIMEOUT_SECS),
        |remaining| match published_pipe_name() {
            Some(name) => forward_to_pipe(&name, payload, remaining, true, overall_deadline),
            None => Err(ForwardError::NotRunning(
                "LeanGet did not publish an IPC pipe".to_string(),
            )),
        },
    ) {
        ProbeOutcome::Done(response) => return Ok(response),
        ProbeOutcome::Abort(message) => return Err(ForwardError::Fatal(message)),
        ProbeOutcome::Retry => {}
    }

    launch_leanget_if_needed().map_err(ForwardError::Fatal)?;
    let deadline = Instant::now() + Duration::from_secs(DISCOVERY_TIMEOUT_SECS);
    let mut last_connect_err = None;
    loop {
        if let Some(name) = published_pipe_name() {
            let open_budget =
                Duration::from_millis(300).min(deadline.saturating_duration_since(Instant::now()));
            match forward_to_pipe(&name, payload, open_budget, true, overall_deadline) {
                Ok(response) => return Ok(response),
                Err(ForwardError::Fatal(message)) => return Err(ForwardError::Fatal(message)),
                Err(ForwardError::ConnectFailed(message)) => {
                    last_connect_err = Some(message);
                }
                Err(ForwardError::NotRunning(_)) => {}
            }
        }
        if Instant::now() >= deadline {
            if let Some(message) = last_connect_err {
                return Err(ForwardError::ConnectFailed(message));
            }
            return Err(ForwardError::NotRunning(
                "LeanGet did not publish an IPC pipe".to_string(),
            ));
        }
        std::thread::sleep(
            Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

/// Rejects a pipe served by another user's process or an image other than the sibling
/// LeanGet executable, using the shared trust gate (RB-13).
fn verify_pipe_server(pipe: &std::fs::File) -> Result<(), String> {
    let expected = sibling_leanget_exe()
        .ok_or_else(|| "could not locate leanget.exe beside the native host".to_string())?;
    ipc_trust::verify_named_pipe_server(pipe, &expected).map_err(|err| err.to_string())
}

/// Mirror of `src/io/ipc.rs::validate_response_line`: the framing newline
/// is not payload, so exactly `MAX_RESPONSE_BYTES` of payload plus `\n` is
/// valid while one more payload byte (or a missing newline at the cap) is
/// not (LG-012).
fn validate_pipe_response(line: &str) -> Result<String, String> {
    match ipc_trust::validate_pipe_response_line(line) {
        Ok(trimmed) => Ok(trimmed.to_string()),
        Err(ResponseLineError::Empty) => Err("empty response from LeanGet".to_string()),
        Err(ResponseLineError::MissingNewline | ResponseLineError::TooLarge) => {
            Err("response from LeanGet exceeds the size cap".to_string())
        }
    }
}

fn forward_to_pipe(
    pipe_name: &str,
    payload: &[u8],
    open_timeout: Duration,
    retry_not_found: bool,
    overall_deadline: Instant,
) -> Result<String, ForwardError> {
    let mut pipe = open_pipe_with_retry(pipe_name, open_timeout, retry_not_found)?;
    verify_pipe_server(&pipe).map_err(ForwardError::Fatal)?;

    // Blocking pipe I/O has no timeout in std: bound the whole exchange so a wedged LeanGet can
    // never leave the browser extension waiting forever (the process exits right after).
    let payload = payload.to_vec();
    let exchange_budget =
        PIPE_EXCHANGE_TIMEOUT.min(overall_deadline.saturating_duration_since(Instant::now()));
    if exchange_budget.is_zero() {
        return Err(ForwardError::Fatal(
            "timed out waiting for LeanGet to answer".to_string(),
        ));
    }
    run_with_timeout(exchange_budget, move || {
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
        let validated = validate_pipe_response(&line)?;
        // Extra data after the response line (a second smuggled message)
        // refuses the reply instead of being silently dropped. Check the
        // reader's buffer plus a non-blocking pipe peek: the server waits
        // for us to close, so a blocking read would stall the exchange.
        if reader.buffer().iter().any(|&byte| byte != b'\r')
            || pipe_has_pending_bytes(reader.get_ref().get_ref())
        {
            return Err("extra data after LeanGet response".to_string());
        }
        Ok(validated)
    })
    .map_err(ForwardError::Fatal)
}

/// Non-blocking check for bytes still queued on the pipe.
fn pipe_has_pending_bytes(pipe: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::PeekNamedPipe;

    let mut available = 0u32;
    // SAFETY: `pipe` is a live connected pipe handle owned by the caller;
    // only the available-bytes out-pointer is provided.
    unsafe {
        PeekNamedPipe(
            HANDLE(pipe.as_raw_handle()),
            None,
            0,
            None,
            Some(&mut available),
            None,
        )
    }
    .is_ok_and(|()| available > 0)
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

/// Opens the pipe, retrying while it is busy until `timeout`. With `retry_not_found`, a missing
/// pipe also keeps retrying until the deadline (both the initial-probe budget loop in
/// `forward_with_discovery` and the post-launch discovery loop rely on that); without it, a
/// missing pipe is reported immediately as `NotRunning`.
fn refreshed_pipe_name(current: &str, published: Option<&str>) -> String {
    match published {
        Some(fresh) if fresh != current => fresh.to_string(),
        _ => current.to_string(),
    }
}

fn open_pipe_with_retry(
    pipe_name: &str,
    timeout: Duration,
    retry_not_found: bool,
) -> Result<std::fs::File, ForwardError> {
    let deadline = Instant::now() + timeout;
    // LG-013: take up a freshly published pipe name instead of burning the
    // whole retry budget on a stale GUID after a crash/restart.
    let mut current_name = pipe_name.to_string();
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .open(&current_name)
        {
            Ok(file) => return Ok(file),
            Err(err) => {
                if !retry_not_found && is_pipe_not_found(&err) {
                    return Err(classify_open_error(&current_name, &err));
                }
                if is_pipe_not_found(&err) {
                    let refreshed =
                        refreshed_pipe_name(&current_name, published_pipe_name().as_deref());
                    if refreshed != current_name {
                        current_name = refreshed;
                        continue;
                    }
                }
                if Instant::now() >= deadline {
                    return Err(classify_open_error(&current_name, &err));
                }
                std::thread::sleep(
                    Duration::from_millis(50)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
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
    use super::ipc_trust::{pipe_image_matches_expected, pipe_server_image_is_leanget};
    use super::*;
    use std::io::Cursor;
    use std::path::Path;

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
        assert!(
            validate_pipe_response("\n").is_err(),
            "empty payload rejected"
        );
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
        assert!(pipe_server_image_is_leanget(
            "leanget.exe",
            Path::new(r"C:\app\leanget.exe")
        ));
        assert!(!pipe_server_image_is_leanget(
            "evil.exe",
            Path::new(r"C:\app\leanget.exe")
        ));
        // LG-010 production path: exact sibling path only.
        assert!(pipe_image_matches_expected(
            r"C:\LeanGet\leanget.exe",
            Path::new(r"c:/leanget/leanget.exe")
        ));
        assert!(
            pipe_image_matches_expected(
                r"\\?\UNC\Server\Share\LeanGet\leanget.exe",
                Path::new(r"\\Server\Share\LeanGet\leanget.exe")
            ),
            "extended-length UNC prefix must normalize to the plain UNC path"
        );
        assert!(
            !pipe_image_matches_expected(
                r"C:\Temp\leanget.exe",
                Path::new(r"C:\LeanGet\leanget.exe")
            ),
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
        // A non-not-found connect error must not trigger launching a duplicate LeanGet.
        let connect_failed = classify_probe(Err(ForwardError::ConnectFailed(
            "access denied".to_string(),
        )));
        assert!(
            matches!(connect_failed, ProbeOutcome::Abort(ref message) if message == "access denied"),
            "{connect_failed:?}"
        );
        // A missing pipe is the only case that may launch/retry LeanGet.
        let not_running = classify_probe(Err(ForwardError::NotRunning(
            "pipe not published".to_string(),
        )));
        assert!(
            matches!(not_running, ProbeOutcome::Retry),
            "{not_running:?}"
        );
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
            ForwardError::ConnectFailed("busy".to_string()).into_message(),
            "busy"
        );
        assert_eq!(
            ForwardError::Fatal("malformed".to_string()).into_message(),
            "malformed"
        );
    }

    #[test]
    fn open_errors_classify_not_found_separately_from_other_os_errors() {
        for code in [2, 3] {
            let err = std::io::Error::from_raw_os_error(code);
            assert!(
                matches!(
                    classify_open_error(r"\\.\pipe\test", &err),
                    ForwardError::NotRunning(_)
                ),
                "OS error {code} must classify as NotRunning"
            );
        }
        for code in [5, 231] {
            let err = std::io::Error::from_raw_os_error(code);
            assert!(
                matches!(
                    classify_open_error(r"\\.\pipe\test", &err),
                    ForwardError::ConnectFailed(_)
                ),
                "OS error {code} must classify as ConnectFailed"
            );
        }
    }

    #[test]
    fn payloads_with_raw_line_breaks_are_rejected() {
        assert!(!payload_has_line_break(br#"{"cmd":"ping"}"#));
        assert!(payload_has_line_break(b"{\"cmd\":\"ping\"}\n"));
        assert!(payload_has_line_break(b"{\"cmd\":\"ping\"}\r\n"));
    }

    #[test]
    fn only_json_object_payloads_are_forwardable() {
        // F3: trimmed payload must be a JSON object; anything else is refused before forwarding.
        assert!(payload_is_json_object(br#"{"cmd":"ping"}"#));
        assert!(payload_is_json_object(b"  {\"cmd\":\"ping\"}  "));
        assert!(!payload_is_json_object(b"not json"));
        assert!(!payload_is_json_object(br#"["ping"]"#));
        assert!(!payload_is_json_object(br#""ping""#));
        assert!(!payload_is_json_object(b""));
    }

    #[test]
    fn initial_probe_retries_not_running_until_the_pipe_appears_within_budget() {
        // F8a: not-found inside the budget is retried, so no spurious launch happens.
        use std::cell::Cell;
        let attempts = Cell::new(0u32);
        let outcome = probe_initial_within_budget(Duration::from_secs(5), |_remaining| {
            attempts.set(attempts.get() + 1);
            if attempts.get() < 3 {
                Err(ForwardError::NotRunning("pipe not found yet".to_string()))
            } else {
                Ok("{\"ok\":true}".to_string())
            }
        });
        assert!(
            matches!(outcome, ProbeOutcome::Done(ref response) if response.contains("\"ok\":true")),
            "{outcome:?}"
        );
        assert_eq!(attempts.get(), 3);
    }

    #[test]
    fn initial_probe_only_reports_retry_after_the_budget_expires() {
        // F8a: a persistently missing pipe yields Retry (launch allowed) only at budget expiry.
        let started = Instant::now();
        let outcome = probe_initial_within_budget(Duration::from_millis(120), |_remaining| {
            Err(ForwardError::NotRunning("still missing".to_string()))
        });
        assert!(matches!(outcome, ProbeOutcome::Retry), "{outcome:?}");
        assert!(started.elapsed() >= Duration::from_millis(120));
    }

    #[test]
    fn initial_probe_aborts_immediately_on_connect_failed_without_launching() {
        // F8a preserved rule: ConnectFailed aborts on the first attempt and never launches.
        use std::cell::Cell;
        let attempts = Cell::new(0u32);
        let outcome = probe_initial_within_budget(Duration::from_secs(5), |_remaining| {
            attempts.set(attempts.get() + 1);
            Err(ForwardError::ConnectFailed("access denied".to_string()))
        });
        assert!(
            matches!(outcome, ProbeOutcome::Abort(ref message) if message == "access denied"),
            "{outcome:?}"
        );
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn initial_probe_hands_each_attempt_the_remaining_budget() {
        // Busy semantics live inside one attempt: it may consume up to the remaining budget
        // (here the full initial budget on the first call, within clock-reading slack), so a
        // pipe busy longer than any short slice no longer aborts as ConnectFailed early.
        use std::cell::RefCell;
        let budget = Duration::from_secs(5);
        let remainings = RefCell::new(Vec::new());
        let outcome = probe_initial_within_budget(budget, |remaining| {
            remainings.borrow_mut().push(remaining);
            if remainings.borrow().len() < 2 {
                Err(ForwardError::NotRunning("pipe not found yet".to_string()))
            } else {
                Ok("{\"ok\":true}".to_string())
            }
        });
        assert!(matches!(outcome, ProbeOutcome::Done(_)), "{outcome:?}");
        let remainings = remainings.borrow();
        assert_eq!(remainings.len(), 2);
        assert!(
            remainings[0] <= budget && remainings[0] >= budget - Duration::from_millis(10),
            "first attempt must receive the full remaining budget, got {:?}",
            remainings[0]
        );
        assert!(
            remainings[1] < remainings[0],
            "later attempts receive only what is left: {:?} then {:?}",
            remainings[0],
            remainings[1]
        );
    }

    /// Creates a discovery fixture with the production claim DACL (protected:
    /// current user + SYSTEM, the exact P2-2 template) instead of inheriting the temp
    /// directory DACL via `fs::write`. Under a full administrator token (GitHub
    /// Windows runners) plain files are owned by BUILTIN\Administrators, and
    /// `read_discovery_handle_safe` rightly refuses BA-owned files whose DACL
    /// is not exactly this template.
    fn write_discovery_fixture(path: &Path, content: &[u8]) {
        use std::io::Write as _;
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::FromRawHandle;
        use windows::Win32::Foundation::{FALSE, GENERIC_WRITE, HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        use windows::Win32::Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
        };
        use windows::core::{HSTRING, PCWSTR};

        let _ = std::fs::remove_file(path);
        let sid = ipc_trust::current_user_sid_string().expect("current user SID");
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is a valid NUL-terminated SDDL string; `descriptor` receives
        // a LocalAlloc allocation freed below once CreateFileW has copied the DACL.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
            .expect("template DACL descriptor");
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: FALSE,
        };
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is NUL-terminated; `attrs` points at the live descriptor
        // for the duration of the call, which copies the DACL into the new file.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ,
                Some(&attrs),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .expect("create discovery fixture");
        // SAFETY: `descriptor` was allocated by the conversion above and ownership
        // stays with this scope; CreateFileW has copied the DACL by now.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        // SAFETY: `handle` is a valid owned file handle returned by CreateFileW.
        let mut file = unsafe { std::fs::File::from_raw_handle(handle.0 as _) };
        file.write_all(content).expect("write discovery fixture");
    }

    #[test]
    fn discovery_file_reader_reads_owned_regular_file_and_enforces_cap() {
        let dir = std::env::temp_dir().join(format!("leanget_host_disc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("ipc-pipe");
        let pipe_name = r"\\.\pipe\LeanGet.IPC.0123456789abcdef0123456789abcdef";
        write_discovery_fixture(&path, pipe_name.as_bytes());

        assert_eq!(
            ipc_trust::read_discovery_file_safe(&path, 4096).as_deref(),
            Some(pipe_name)
        );
        assert_eq!(
            ipc_trust::read_discovery_file_safe(&path, 8),
            None,
            "oversized discovery file must be rejected"
        );
        assert_eq!(
            ipc_trust::read_discovery_file_safe(&dir.join("missing"), 4096),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod lg013_tests {
    use super::refreshed_pipe_name;
    #[test]
    fn refreshed_pipe_name_takes_up_fresh() {
        assert_eq!(refreshed_pipe_name("old", Some("new")), "new");
        assert_eq!(refreshed_pipe_name("old", Some("old")), "old");
        assert_eq!(refreshed_pipe_name("old", None), "old");
    }
}

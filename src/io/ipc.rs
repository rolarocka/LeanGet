//! Per-user Named Pipe IPC between `leanget.exe`, `leanget-host.exe` and the CLI.
//!
//! Trust model (LG-021): the pipe name is a per-start GUID published through a per-user
//! discovery file (`%LOCALAPPDATA%\LeanGet\ipc-pipe`, ACL-protected), the pipe DACL grants
//! the current user, SYSTEM and Administrators only, and clients verify both the server process SID *and* that the
//! server process image is LeanGet itself before sending any bytes. Residual risk is a
//! same-user process that is itself LeanGet-named or runs inside the user's session with
//! equal integrity - accepted for a single-user desktop app; cross-user access is blocked
//! by the GUID name, the DACL and the discovery-file ACL together.
//!
//! RB-04 residual (accepted): Windows named pipes expose only the peer PID
//! (GetNamedPipeClientProcessId / GetNamedPipeServerProcessId), so the peer identity check
//! opens that PID and compares the token SID and the exact process image path. A same-user
//! attacker winning a process-exit/PID-reuse race between the PID query and OpenProcess
//! while a duplicated pipe handle keeps the connection alive is theoretically possible;
//! it needs local code execution as this user and is accepted for the desktop threat model.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_CONNECTED,
    FALSE, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_READ,
    PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe, WaitNamedPipeW,
};
use windows::Win32::System::Threading::OpenProcessToken;
use windows::core::HSTRING;

use crate::core::log_redact::redact_log_text;
use crate::core::model::AddDownloadRequest;

pub use crate::io::ipc_trust::PIPE_NAME_PREFIX;
pub use crate::io::ipc_trust::valid_pipe_name;
use crate::io::ipc_trust::{
    DiscoveryClaim, OwnedProcessHandle, OwnedTokenHandle, ResponseLineError, ServerTrustError,
    current_process_start_filetime, current_user_sid_string, discovery_owner_is_dead,
    format_discovery_content, parse_discovery_content, pipe_image_matches_expected,
    pipe_server_image_is_leanget, process_image_path, token_user_sid_string,
};
#[cfg(test)]
use crate::io::ipc_trust::{current_token_owner_sid_string, owner_matches_current_token};
const MAX_PIPE_REQUEST_BYTES: usize = crate::io::ipc_trust::MAX_PIPE_RESPONSE_BYTES;

/// Upper bound on simultaneously connected clients (one pipe instance + one worker thread each).
const MAX_PIPE_INSTANCES: u32 = 16;
/// Hard upper bound on concurrently active connection workers. When reached, a newly accepted
/// connection is closed immediately instead of spawning another thread (never blocks the accept
/// loop).
const MAX_ACTIVE_WORKERS: usize = 8;
/// A client must deliver its request line within this window or the connection is dropped.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// After answering, wait at most this long for the client to read the reply and close.
const RESPONSE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Poll cadence of the bounded (non-blocking) pipe reads.
const POLL_INTERVAL: Duration = Duration::from_millis(2);
/// How long an early-bound server holds a request while the application finishes starting.
const HANDLER_READY_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for a client to receive its reply (covers `HANDLER_READY_TIMEOUT` + read window).
const CLIENT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(20);
/// Bounded wait for the accept thread to stop when the server is dropped.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_BACKOFF_MIN: Duration = Duration::from_millis(50);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(2);
/// LG-R17-003: cadence of the discovery-file heartbeat that keeps a live
/// primary's claim mtime fresh (see `STALE_DISCOVERY_AGE`). Must stay below
/// `STALE_DISCOVERY_AGE` — asserted at compile time below and in tests.
const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("named pipe I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Win32 pipe error: {0}")]
    Win32(#[from] windows::core::Error),
    #[error("invalid response from LeanGet")]
    EmptyResponse,
    /// LG-R18-002: the send budget ran out before the exchange helper thread
    /// was spawned, so provably no bytes were written and the command was
    /// never dispatched. Distinct from the post-write `Io(TimedOut)` the
    /// helper-thread wait returns, which may already have dispatched.
    #[error("timed out before sending the command to LeanGet")]
    TimedOutBeforeSend,
    #[error("IPC payload exceeds the maximum message size")]
    PayloadTooLarge,
    #[error("another LeanGet instance already owns the IPC pipe")]
    AlreadyRunning,
    #[error("the IPC pipe is served by a different user")]
    ForeignServer,
    #[error("the IPC pipe is not served by LeanGet")]
    WrongServerImage,
    #[error("the IPC pipe client is not LeanGet or its native host")]
    WrongClientImage,
}

/// Win32 codes for the open-phase failures `send_ipc_command_with_timeout`
/// can return before any byte is written: file/path not found (the pipe is
/// not bound yet) and pipe busy (all instances busy). LG-R18-001/002.
const ERROR_FILE_NOT_FOUND_CODE: i32 = 2;
const ERROR_PATH_NOT_FOUND_CODE: i32 = 3;
const ERROR_PIPE_BUSY_CODE: i32 = 231;

impl IpcError {
    /// LG-R18-002 classification for errors from
    /// [`send_ipc_command_with_timeout`]: `true` only when the error proves
    /// the command never reached dispatch — the pipe could not be opened
    /// (not found / busy) or the budget expired before the exchange started
    /// ([`IpcError::TimedOutBeforeSend`]). Every other send error (helper
    /// write/read failures and the post-write `Io(TimedOut)` wait) may
    /// already have dispatched and must be treated as terminal by callers:
    /// never resend. Open-phase codes are the only `Io` shapes classified
    /// here because post-write pipe errors carry different raw codes
    /// (broken pipe etc.), so this cannot misclassify a post-write error.
    pub fn send_never_dispatched(&self) -> bool {
        match self {
            Self::TimedOutBeforeSend | Self::PayloadTooLarge => true,
            Self::Io(err) => matches!(
                err.raw_os_error(),
                Some(ERROR_FILE_NOT_FOUND_CODE)
                    | Some(ERROR_PATH_NOT_FOUND_CODE)
                    | Some(ERROR_PIPE_BUSY_CODE)
            ),
            _ => false,
        }
    }
}

/// LG-R18-001/002: server replies that refuse a command *before* dispatch —
/// the handler slot timed out while the primary is still starting
/// (`"LeanGet is still starting; try again"`) or the shutdown gate refused
/// it (`"LeanGet is shutting down"`, held across the gate check and the
/// dispatch in `serve_connection`, so the handler never ran). The fragments
/// are the existing server messages; a rejection carrying either proves
/// nothing was dispatched, so a forwarder may retry or move to a successor
/// primary. Any other rejection stays terminal.
pub fn is_pre_dispatch_rejection(message: &str) -> bool {
    message.contains("still starting") || message.contains("shutting down")
}

const MAX_BATCH_IPC_ITEMS: usize = 200;

/// Version of the extension <-> app message protocol. Requests carry it as `"v"` and every reply
/// carries it as `"protocol"`, so the browser extension (which updates on its own once it is in a
/// store) and the app can tell each other apart. Bump it only for an incompatible change; additive
/// fields keep the number. A request without `"v"` is treated as version 1.
pub const IPC_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    AddDownload(AddDownloadRequest),
    AddBatch { items: Vec<AddDownloadRequest> },
    ShowMain,
    ShowMini,
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpcResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    /// Protocol spoken by the answering app; `None` when an app older than 0.1.5 answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    /// Version of the answering app (`Cargo.toml`), shown by the extension popup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// Number of items queued by a batch command (`None` for non-batch commands).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<usize>,
    /// Number of items rejected by a batch command (`None` for non-batch commands).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<usize>,
    /// URLs actually queued by a batch command, in batch order (`None` for
    /// non-batch commands and replies from older apps). Lets the extension
    /// drop exactly those URLs from a partial-batch retry instead of
    /// re-sending them. Additive: older clients ignore the unknown field.
    #[serde(
        rename = "queuedUrls",
        alias = "queued_urls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub queued_urls: Option<Vec<String>>,
    /// LG-R15-006: `true` when a single add was absorbed by URL dedup — the
    /// download was already queued and nothing new started. Additive: absent
    /// (older apps) reads as `false`. For batches see `already_queued_count`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub already_queued: bool,
    /// LG-R15-006: number of batch items absorbed by URL dedup (`added` counts
    /// only newly created rows; `added + already_queued_count` is the number
    /// of URLs now queued, matching `queuedUrls`). `None` for non-batch replies
    /// and older apps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_queued_count: Option<usize>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl IpcResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
            protocol: Some(IPC_PROTOCOL_VERSION),
            app_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            added: None,
            failed: None,
            queued_urls: None,
            already_queued: false,
            already_queued_count: None,
        }
    }

    /// LG-R15-006: a successful single add that deduped against an
    /// already-queued download (nothing new started).
    pub fn already_queued() -> Self {
        Self {
            already_queued: true,
            ..Self::ok()
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            error: Some(msg.into()),
            ok: false,
            ..Self::ok()
        }
    }

    pub fn batch_result(added: usize, failed: usize, error: Option<String>) -> Self {
        Self {
            ok: added > 0 && failed == 0,
            error,
            added: Some(added),
            failed: Some(failed),
            ..Self::ok()
        }
    }

    /// LG-R15-006: batch reply with the dedup split — `added` counts only
    /// newly created rows, `already_queued_count` the items absorbed by URL
    /// dedup. Ok when every item landed (created or already queued) and at
    /// least one item is queued.
    pub fn batch_result_with_dedup(
        added: usize,
        already_queued_count: usize,
        failed: usize,
        error: Option<String>,
        queued_urls: Vec<String>,
    ) -> Self {
        Self {
            ok: added + already_queued_count > 0 && failed == 0,
            error,
            added: Some(added),
            failed: Some(failed),
            already_queued: already_queued_count > 0,
            already_queued_count: Some(already_queued_count),
            queued_urls: Some(queued_urls),
            ..Self::ok()
        }
    }

    /// Like [`Self::batch_result`], plus the URLs that were actually queued
    /// (in batch order) so a partial-batch retry never re-sends them.
    pub fn batch_result_with_queued_urls(
        added: usize,
        failed: usize,
        error: Option<String>,
        queued_urls: Vec<String>,
    ) -> Self {
        Self {
            queued_urls: Some(queued_urls),
            ..Self::batch_result(added, failed, error)
        }
    }
}

/// Decodes one request line. A request that asks for a newer protocol than this app speaks is
/// refused with a message the extension can show, instead of being half-understood.
#[allow(clippy::result_large_err)]
pub fn decode_request(line: &str) -> Result<IpcCommand, IpcResponse> {
    let value: serde_json::Value = serde_json::from_str(line.trim())
        .map_err(|e| IpcResponse::err(format!("invalid command JSON: {e}")))?;
    // Duplicate keys are refused at any nesting level: serde_json's
    // last-wins would let a smuggled second "cmd"/"url" silently replace
    // the first, and different parsers disagree on which wins.
    if json_has_duplicate_keys(line.trim()) {
        return Err(IpcResponse::err(
            "invalid command JSON: duplicate object keys",
        ));
    }
    // F2: a present `"v"` must be an unsigned integer in range; a string, float, negative,
    // zero or out-of-u64 value must not silently collapse to version 1. A missing key stays v1.
    let requested = match value.get("v") {
        None => 1,
        Some(version) => match version.as_u64() {
            Some(version) if version >= 1 => version,
            _ => {
                return Err(IpcResponse::err(format!(
                    "unsupported protocol version in request (this LeanGet {} speaks {IPC_PROTOCOL_VERSION}). Update LeanGet.",
                    env!("CARGO_PKG_VERSION")
                )));
            }
        },
    };
    if requested > u64::from(IPC_PROTOCOL_VERSION) {
        return Err(IpcResponse::err(format!(
            "The browser extension needs a newer LeanGet (protocol {requested}, this LeanGet {} speaks {IPC_PROTOCOL_VERSION}). Update LeanGet.",
            env!("CARGO_PKG_VERSION")
        )));
    }
    serde_json::from_value::<IpcCommand>(value)
        .map_err(|e| IpcResponse::err(format!("invalid command JSON: {e}")))
}

/// True when any JSON object in `text` repeats a key (compared after
/// string unescaping, so `"cmd"` and `"\u0063md"` collide). Malformed
/// JSON returns `false` here — the real parser reports that error; this
/// scan only needs to be exact on well-formed input. Bounded by the
/// pipe request cap, linear in the input.
fn json_has_duplicate_keys(text: &str) -> bool {
    fn parse_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
        if bytes.get(start) != Some(&b'"') {
            return None;
        }
        let mut out = String::new();
        let mut i = start + 1;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => return Some((out, i + 1)),
                b'\\' => {
                    let esc = *bytes.get(i + 1)?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(bytes.get(i + 2..i + 6)?).ok()?;
                            let mut code = u32::from_str_radix(hex, 16).ok()?;
                            i += 6;
                            // Surrogate pair: combine when a low half follows.
                            if (0xD800..0xDC00).contains(&code)
                                && bytes.get(i) == Some(&b'\\')
                                && bytes.get(i + 1) == Some(&b'u')
                                && let Some(low_hex) = bytes
                                    .get(i + 2..i + 6)
                                    .and_then(|b| std::str::from_utf8(b).ok())
                                && let Ok(low) = u32::from_str_radix(low_hex, 16)
                                && (0xDC00..0xE000).contains(&low)
                            {
                                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                i += 6;
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                            continue;
                        }
                        _ => return None,
                    }
                    i += 2;
                }
                _ => {
                    // Copy one UTF-8 char verbatim.
                    let rest = std::str::from_utf8(&bytes[i..]).ok()?;
                    let ch = rest.chars().next()?;
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        None
    }

    let bytes = text.as_bytes();
    // Stack of per-object key sets; `None` marks an array level.
    let mut stack: Vec<Option<std::collections::HashSet<String>>> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                stack.push(Some(std::collections::HashSet::new()));
                i += 1;
            }
            b'[' => {
                stack.push(None);
                i += 1;
            }
            b'}' | b']' => {
                stack.pop();
                i += 1;
            }
            b'"' => {
                let Some((value, next)) = parse_string(bytes, i) else {
                    return false;
                };
                // A string directly inside an object and followed by ':'
                // is a key.
                let mut j = next;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                    j += 1;
                }
                if bytes.get(j) == Some(&b':')
                    && let Some(Some(keys)) = stack.last_mut()
                    && !keys.insert(value)
                {
                    return true;
                }
                i = next;
            }
            _ => i += 1,
        }
    }
    false
}

fn log_ipc(msg: &str) {
    // Release builds have no console (`windows_subsystem = "windows"`), so
    // stderr alone would swallow security-relevant lines (client refusals):
    // keep the debug console copy and write to the diag log as well.
    // LG-SEC-02 hardening: `msg` is built from error Display values by the
    // callers, so the console copy goes through the same redaction as the
    // durable log (diag::note redacts centrally too).
    let msg = redact_log_text(msg);
    eprintln!("[leanget] ipc: {msg}");
    crate::io::diag::note(&format!("ipc: {msg}"));
}

/// Generates a fresh per-user pipe name from an OS GUID. Unlike a fixed global name, another
/// local user cannot pre-create (squat) it before LeanGet starts. Fails closed (`None`) when
/// the OS cannot mint a GUID (LG-021): a clock/pid-derived name is predictable enough for a
/// same-user process to squat, so callers fail closed instead.
pub fn generate_pipe_name() -> Option<String> {
    // SAFETY: `CoCreateGuid` takes no pointers and returns a fresh OS-generated GUID.
    match unsafe { CoCreateGuid() } {
        Ok(guid) => Some(format!("{PIPE_NAME_PREFIX}{:032x}", guid.to_u128())),
        Err(err) => {
            log_ipc(&format!(
                "CoCreateGuid failed ({err}); refusing to fall back to a predictable pipe name"
            ));
            None
        }
    }
}

fn pipe_name_file_at(base: &Path) -> PathBuf {
    base.join("LeanGet").join("ipc-pipe")
}

/// Per-user discovery file for the active pipe name. `%LOCALAPPDATA%` is ACL-protected per user,
/// so another local user cannot read the name (and the pipe DACL blocks connecting to it).
pub fn pipe_name_file() -> Option<PathBuf> {
    // Fail closed without LOCALAPPDATA: a predictable path in shared temp
    // would let another local user squat/symlink the discovery file.
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())?;
    Some(pipe_name_file_at(&base))
}

/// Atomically claims the discovery file for `pipe_name`. Returns `true` only for the process
/// that created it, which makes the single-instance gate race-free across simultaneous starts.
pub fn try_claim_pipe_name(pipe_name: &str) -> std::io::Result<bool> {
    let path = pipe_name_file().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "LOCALAPPDATA is not set; refusing a shared-temp IPC discovery file",
        )
    })?;
    let claimed = claim_pipe_name_at(&path, pipe_name)?;
    if claimed {
        // LG-R17-003: the primary that just published its claim keeps the
        // discovery file's mtime fresh from here on (stopped by
        // `unpublish_pipe_name`, which every release path calls).
        start_heartbeat(pipe_name, &path);
    }
    Ok(claimed)
}

fn claim_pipe_name_at(path: &Path, pipe_name: &str) -> std::io::Result<bool> {
    // LG-R17-002: publish the owner pid and process start time next to the
    // pipe name so a later start can tell a crashed owner from a live one
    // still binding its pipe. The start capture is best-effort: without it
    // the claim still carries the pid (liveness without the reuse guard).
    let content = format_discovery_content(
        pipe_name,
        Some(std::process::id()),
        current_process_start_filetime(),
    );
    claim_pipe_name_with(path, |file| {
        file.write_all(content.as_bytes())?;
        file.sync_all()
    })
}

fn claim_pipe_name_with<F>(path: &Path, write_claim: F) -> std::io::Result<bool>
where
    F: FnOnce(&mut std::fs::File) -> std::io::Result<()>,
{
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    match create_private_claim_file(path) {
        Ok(mut file) => {
            if let Err(err) = write_claim(&mut file) {
                // The file was created by this call, so remove the
                // partial/empty claim through the still-open handle: a
                // path-based remove could delete a successor's claim that
                // replaced ours in the meantime. Otherwise the next start
                // would see `AlreadyExists` and fail to claim the pipe.
                let _ = crate::io::atomic_fs::delete_file_via_handle(&file);
                drop(file);
                return Err(err);
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err),
    }
}

/// RB-06: creates the discovery file exclusively with an explicit protected DACL
/// (current user, SYSTEM) instead of inheriting whatever ACL the
/// parent directory happens to carry, matching the IPC pipe's own security.
fn create_private_claim_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;

    let security = PipeSecurity::current_user_only().map_err(std::io::Error::from)?;
    let attrs = security.attributes();
    let wide = HSTRING::from(path.as_os_str());
    // SAFETY: `wide` is a NUL-terminated UTF-16 path; `attrs` points to the security
    // descriptor owned by `security` for the duration of the call, and CreateFileW copies
    // the DACL into the created file. The returned handle transfers to `File` exclusively.
    let handle = unsafe {
        CreateFileW(
            &wide,
            // DELETE so a failed claim write can remove the partial claim
            // through this handle (identity), never by path.
            GENERIC_WRITE.0 | windows::Win32::Storage::FileSystem::DELETE.0,
            FILE_SHARE_READ,
            Some(&attrs),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|err| {
        // ERROR_FILE_EXISTS (80) / ERROR_ALREADY_EXISTS (183): another claim won the race.
        // windows::core::Error carries an HRESULT, so compare the Win32 code on it.
        if err.code() == windows::Win32::Foundation::ERROR_FILE_EXISTS.to_hresult()
            || err.code() == windows::Win32::Foundation::ERROR_ALREADY_EXISTS.to_hresult()
        {
            std::io::Error::new(std::io::ErrorKind::AlreadyExists, err.to_string())
        } else {
            std::io::Error::from(err)
        }
    })?;
    // SAFETY: `handle` is a valid owned file handle returned by CreateFileW.
    Ok(unsafe { std::fs::File::from_raw_handle(handle.0 as _) })
}

/// Length-capped discovery-file read (LG-004): delegates to the shared handle-based
/// reader so reparse points are refused and the owner SID is verified on the open handle
/// with no path TOCTOU.
fn read_discovery_capped(path: &Path) -> Option<String> {
    crate::io::ipc_trust::read_discovery_file_safe(path, 4096)
}

/// Reads and validates the published pipe name. `None` means missing, stale or tampered.
/// LG-R17-002: reads the pipe name from line 1 of the v2 format; the appended
/// `pid=`/`start=` lines are for the stale judgment only.
pub fn published_pipe_name() -> Option<String> {
    let raw = read_discovery_capped(&pipe_name_file()?)?;
    parse_discovery_content(&raw)
        .filter(|claim| valid_pipe_name(&claim.pipe_name))
        .map(|claim| claim.pipe_name)
}

/// The native host is the sibling binary beside the app exe. Delegates to the
/// exact-path normalized comparison so casing, slash direction and an
/// extended-length prefix on either side never reject the real bridge
/// (LG-002), while a host-named binary elsewhere still fails.
fn pipe_client_is_sibling_host(image_path: &str, expected_app_exe: &Path) -> bool {
    let Some(parent) = expected_app_exe.parent() else {
        return false;
    };
    if parent.as_os_str().is_empty() {
        return false;
    }
    let expected_host = expected_app_exe.with_file_name("leanget-host.exe");
    pipe_image_matches_expected(image_path, &expected_host)
}

/// Removes the discovery file if it still points at `pipe_name` (best effort).
/// Also stops the claim heartbeat (LG-R17-003): every primary release path
/// (server drop, panic hook, claim rollback in `main`) funnels through here.
pub fn unpublish_pipe_name(pipe_name: &str) {
    stop_heartbeat();
    if let Some(path) = pipe_name_file() {
        unpublish_pipe_name_at(&path, pipe_name);
    }
}

fn unpublish_pipe_name_at(path: &Path, pipe_name: &str) {
    // Delete through a handle whose content was verified on that same
    // handle (LG-047 pattern): a path-based remove after a separate read
    // could delete a successor's fresh claim swapped in between.
    delete_discovery_file_via_handle(path, pipe_name);
}

/// The single claim heartbeat (LG-R17-003): stop flag + thread of the claim
/// this process currently owns, if any. A process claims at most once at a
/// time, so one slot is enough; starting a new heartbeat stops the old one.
static HEARTBEAT: Mutex<Option<(Arc<AtomicBool>, JoinHandle<()>)>> = Mutex::new(None);

/// Starts the heartbeat for a just-published claim. Best effort: a spawn
/// failure only loses the mtime freshness (the v2 pid check in
/// `valid_claim_is_stale` still protects a live owner), so it is logged
/// instead of failing the claim that already succeeded.
fn start_heartbeat(pipe_name: &str, path: &Path) {
    // Replace any previous heartbeat (e.g. a rolled-back claim in the same
    // process) before installing the new one.
    stop_heartbeat();

    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_pipe = pipe_name.to_string();
    let thread_path = path.to_path_buf();
    let spawned = thread::Builder::new()
        .name("leanget-ipc-heartbeat".to_string())
        .spawn(move || {
            while !thread_stop.load(Ordering::Acquire) {
                sleep_unless_shutdown(HEARTBEAT_INTERVAL, &thread_stop);
                if thread_stop.load(Ordering::Acquire) {
                    break;
                }
                heartbeat_touch_at(&thread_path, &thread_pipe);
            }
        });
    match spawned {
        Ok(handle) => {
            let mut slot = HEARTBEAT.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = Some((stop, handle));
        }
        Err(err) => log_ipc(&format!("cannot start IPC claim heartbeat: {err}")),
    }
}

/// Stops the claim heartbeat, if any, joining it with a bounded wait (the
/// loop wakes every <=20 ms of `sleep_unless_shutdown`, so the join normally
/// returns at once; a wedged touch detaches instead of hanging shutdown).
fn stop_heartbeat() {
    let taken = HEARTBEAT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let Some((stop, handle)) = taken else {
        return;
    };
    stop.store(true, Ordering::Release);
    let deadline = Instant::now() + SHUTDOWN_JOIN_TIMEOUT;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    if handle.is_finished() {
        let _ = handle.join();
    } else {
        log_ipc("IPC claim heartbeat did not stop in time; detaching");
    }
}

/// One heartbeat tick: bumps the discovery file's mtime, but only while its
/// content still names our pipe. The content is re-read immediately before
/// the touch (the same read-check pattern as `unpublish_pipe_name_at`), and
/// the touch itself only sets file times (`FILE_WRITE_ATTRIBUTES`, no data
/// write), so it can never clobber a stealer's claim content. Residual race
/// (accepted): between the re-read and `set_modified` a stealer could
/// replace the file, and we would bump the stealer's mtime instead — bounded
/// harm, since the stealer is then the primary with its own heartbeat.
fn heartbeat_touch_at(path: &Path, pipe_name: &str) -> bool {
    use std::io::{Seek, SeekFrom};
    use std::os::windows::fs::OpenOptionsExt;

    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_WRITE,
        FILE_WRITE_ATTRIBUTES,
    };

    // Open first, verify the content on THIS handle, then touch through
    // it: the file object whose mtime moves is provably the claim we read,
    // never a successor's claim swapped in after a path-based check.
    let mut file = match OpenOptions::new()
        .access_mode(FILE_GENERIC_READ.0 | FILE_WRITE_ATTRIBUTES.0)
        // Share delete so a stealer's removal is never blocked by our brief
        // handle; the touch then lands on the unlinked file and is harmless.
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(_) => return false,
    };
    let Some(raw) = crate::io::ipc_trust::read_discovery_handle_safe(&mut file, 4096) else {
        return false;
    };
    if !parse_discovery_content(&raw).is_some_and(|claim| claim.pipe_name == pipe_name) {
        return false;
    }
    let _ = file.seek(SeekFrom::Start(0));
    file.set_modified(std::time::SystemTime::now()).is_ok()
}

/// How long an invalid discovery file must be untouched before it is treated as a crash
/// artifact. A live claim writes its name immediately after `create_new`, so a real writer is
/// far below this age; requiring it avoids deleting a claim another process is still filling in.
const STALE_DISCOVERY_AGE: Duration = Duration::from_secs(2);

/// LG-R17-003 invariant: a live primary's heartbeat must land well inside
/// the stale window, or its own claim would look like a crash artifact.
const _: () = assert!(HEARTBEAT_INTERVAL.as_millis() < STALE_DISCOVERY_AGE.as_millis());

/// Removes a discovery file that does not contain a valid pipe name once it is clearly stale
/// (see `STALE_DISCOVERY_AGE`). Without this, an empty file left by a hard kill between
/// `create_new` and the first write would make every later start fail the single-instance gate.
pub fn discard_stale_discovery_file() -> bool {
    match pipe_name_file() {
        Some(path) => discard_stale_discovery_file_at(&path, STALE_DISCOVERY_AGE),
        None => false,
    }
}

/// True only when the discovery file still names `pipe_name`, that claim is at least
/// `STALE_DISCOVERY_AGE` old, and a re-read shows the content unchanged. A winner publishes
/// its claim immediately before binding its pipe, so a young claim may simply be a primary
/// that is still starting; unpublishing it would let a second primary in (LG-001).
/// LG-R17-002: a v2 claim (with `pid=`) instead requires the owner process
/// to be definitively dead (see `valid_claim_is_stale_checked`).
pub fn valid_claim_is_stale(pipe_name: &str) -> bool {
    match pipe_name_file() {
        Some(path) => valid_claim_is_stale_at(&path, pipe_name, std::time::SystemTime::now()),
        None => false,
    }
}

/// True when a pipe server is listening on `pipe_name` (or the name exists but is busy).
/// Any error other than "file not found" still means the name exists, matching the
/// `FILE_FLAG_FIRST_PIPE_INSTANCE` probe.
pub fn pipe_name_is_live(pipe_name: &str) -> bool {
    let wide = HSTRING::from(pipe_name);
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 pipe name.
    let waiting = unsafe { WaitNamedPipeW(&wide, 0).as_bool() };
    waiting
        || windows::core::Error::from_win32().code()
            != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult()
}

fn valid_claim_is_stale_at(path: &Path, pipe_name: &str, now: std::time::SystemTime) -> bool {
    valid_claim_is_stale_checked(
        path,
        pipe_name,
        now,
        &pipe_name_is_live,
        &|claim: &DiscoveryClaim| discovery_owner_is_dead(claim),
    )
}

fn valid_claim_is_stale_checked<F: Fn(&str) -> bool, D: Fn(&DiscoveryClaim) -> bool>(
    path: &Path,
    pipe_name: &str,
    now: std::time::SystemTime,
    pipe_is_live: &F,
    owner_is_dead: &D,
) -> bool {
    let Some(first_raw) = read_discovery_capped(path) else {
        return false;
    };
    let Some(first) = parse_discovery_content(&first_raw) else {
        return false;
    };
    if first.pipe_name != pipe_name {
        return false;
    }
    // Unchanged-content gate shared by both judgments: a claim still being
    // written (or just replaced) is never disturbed.
    let unchanged = || read_discovery_capped(path).is_some_and(|second| second == first_raw);
    if first.owner_pid.is_some() {
        // LG-R17-002 (v2): the owner pid is authoritative. The claim is
        // stale only when the owner is definitively dead (including a
        // start-time mismatch after PID reuse), regardless of the file's
        // age or of whether anything listens on the pipe name — and never
        // stale while the owner lives, even if its pipe has not bound yet
        // or its heartbeat thread is stalled. No age gate: the writer
        // recorded its pid while alive, so a dead pid needs no settling
        // window (a file whose pid line is not written yet parses as
        // legacy below and keeps the age gate).
        return unchanged() && owner_is_dead(&first);
    }
    // Legacy (v1, no pid): the pre-R17 judgment.
    let old_enough = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= STALE_DISCOVERY_AGE);
    old_enough
        && unchanged()
        // RB-12: a valid claim whose pipe is actually listening is never stale, whatever the
        // file's mtime granularity says (FAT/exFAT/SMB can round mtime down by up to 2 s).
        && !pipe_is_live(pipe_name)
}

/// Removes the discovery file for a stale *valid* claim, returning `true` only when this call
/// removed it. P2-1: a primary stalled >=2 s before binding can resume between the caller's
/// stale check and the removal, so pipe liveness is re-checked immediately before the removal
/// below and a now-live claim is left in place for the normal forward/retry path.
///
/// `discard_stale_discovery_file_at` cannot be reused here: it deliberately refuses every
/// valid pipe name (it only clears empty/garbage crash artifacts). The removal stays
/// path-based, so a residual window between the liveness probe and `remove_file` remains;
/// it is bounded by the caller's post-claim liveness re-check and the published-name
/// re-verification in `main` after binding.
pub fn remove_stale_valid_claim(pipe_name: &str) -> bool {
    match pipe_name_file() {
        Some(path) => remove_stale_valid_claim_at(&path, pipe_name),
        None => false,
    }
}

fn remove_stale_valid_claim_at(path: &Path, pipe_name: &str) -> bool {
    remove_stale_valid_claim_checked(
        path,
        pipe_name,
        &pipe_name_is_live,
        &|claim: &DiscoveryClaim| discovery_owner_is_dead(claim),
    )
}

/// LG-047: opens the discovery file with DELETE access and the
/// open-reparse-point flag, re-reads its contents from the handle, and
/// only then marks it for deletion through that same handle.
fn delete_discovery_file_via_handle(path: &Path, pipe_name: &str) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FILE_SHARE_READ, FileDispositionInfo, SetFileInformationByHandle,
    };
    let mut file = match OpenOptions::new()
        .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(_) => return false,
    };
    let Some(raw) = crate::io::ipc_trust::read_discovery_handle_safe(&mut file, 4096) else {
        return false;
    };
    let claimed = parse_discovery_content(&raw)
        .map(|claim| claim.pipe_name)
        .unwrap_or_else(|| raw.trim().to_string());
    if claimed != pipe_name {
        return false;
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: handle is an open handle owned by file with DELETE access;
    // disposition outlives the call and matches FileDispositionInfo layout.
    unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            (&raw const disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .is_ok()
}

fn remove_stale_valid_claim_checked<F: Fn(&str) -> bool, D: Fn(&DiscoveryClaim) -> bool>(
    path: &Path,
    pipe_name: &str,
    pipe_is_live: &F,
    owner_is_dead: &D,
) -> bool {
    if !valid_claim_is_stale_checked(
        path,
        pipe_name,
        std::time::SystemTime::now(),
        pipe_is_live,
        owner_is_dead,
    ) {
        return false;
    }
    // Re-check directly attached to the removal: the stale verdict above may already be
    // stale itself if the owner resumed and bound its pipe in the meantime (P2-1).
    // LG-R17-002: a v2 claim re-proves owner death (pid/start can only move
    // one way here — a reused pid reads as a different start time, still
    // dead); a legacy claim re-proves pipe liveness as before.
    let Some(claim) = read_discovery_capped(path).and_then(|raw| parse_discovery_content(&raw))
    else {
        return false;
    };
    if claim.pipe_name != pipe_name {
        return false;
    }
    if claim.owner_pid.is_some() {
        if !owner_is_dead(&claim) {
            return false;
        }
    } else if pipe_is_live(pipe_name) {
        return false;
    }
    delete_discovery_file_via_handle(path, pipe_name)
}

fn discard_stale_discovery_file_at(path: &Path, min_age: Duration) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FileDispositionInfo, SetFileInformationByHandle,
    };

    // Deny write/delete sharing while inspecting so another instance cannot populate
    // this file between our validity check and deletion; delete via the verified handle
    // so a concurrent path swap cannot delete a freshly created valid discovery file.
    let mut file = match OpenOptions::new()
        .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(_) => return false,
    };
    let Some(raw) = crate::io::ipc_trust::read_discovery_handle_safe(&mut file, 4096) else {
        return false;
    };
    // LG-R17-002: judge the line-1 pipe name, not the whole file — a v2
    // claim's pid=/start= lines must not make it look like garbage.
    if parse_discovery_content(&raw).is_some_and(|claim| valid_pipe_name(&claim.pipe_name)) {
        return false;
    }
    let stale = file
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age >= min_age);
    if !stale {
        return false;
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: `handle` is an open handle owned by `file` with `DELETE` access; `disposition`
    // outlives the call and matches `FileDispositionInfo`'s expected layout.
    unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            (&raw const disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .is_ok()
}

/// Security descriptor that lets only the current user (plus SYSTEM) open
/// the pipe. The process default DACL can be broader (for example for elevated accounts), so
/// an explicit DACL keeps other local users off the IPC endpoint regardless of token policy.
struct PipeSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
}

// SAFETY: the descriptor points to an immutable OS allocation owned by `PipeSecurity`. Sharing
// it across threads only reads the pointer while `CreateNamedPipeW` copies the DACL, and the
// allocation is freed exactly once on drop.
unsafe impl Send for PipeSecurity {}
unsafe impl Sync for PipeSecurity {}

/// Canonical SID string shape (`S-<rev>-<authority>-<sub>...`, digits and
/// dashes only, bounded length) for safe SDDL template interpolation.
fn valid_sid_string(sid: &str) -> bool {
    sid.len() <= 184
        && sid.starts_with("S-")
        && sid[2..]
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        && sid.matches('-').count() >= 2
}

impl PipeSecurity {
    fn current_user_only() -> Result<Self, windows::core::Error> {
        // SAFETY: both OS allocations are owned by this scope; the SDDL descriptor is stored in
        // `self` and freed on drop, the SID string is freed immediately after copying.
        unsafe {
            let sid = current_user_sid_string()?;
            // The SID is interpolated into an SDDL template: accept only
            // the canonical numeric shape so nothing else can ever widen
            // the DACL through template injection.
            if !valid_sid_string(&sid) {
                return Err(windows::core::Error::from_hresult(
                    ERROR_ACCESS_DENIED.to_hresult(),
                ));
            }
            let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"));
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
            Ok(Self { descriptor })
        }
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0,
            bInheritHandle: FALSE,
        }
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        if !self.descriptor.is_invalid() {
            // SAFETY: `descriptor` was allocated by
            // `ConvertStringSecurityDescriptorToSecurityDescriptorW` and is owned by `self`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.descriptor.0)));
            }
        }
    }
}

/// Rejects a pipe served by another user's process or by an image other than LeanGet.
/// Delegates to the shared trust gate (RB-13) used by both the app and the native host.
fn verify_pipe_server(pipe: &std::fs::File) -> Result<(), IpcError> {
    let expected = std::env::current_exe().map_err(|_| IpcError::WrongServerImage)?;
    match crate::io::ipc_trust::verify_named_pipe_server(pipe, &expected) {
        Ok(()) => Ok(()),
        Err(ServerTrustError::ForeignUser) => Err(IpcError::ForeignServer),
        Err(ServerTrustError::WrongImage(_)) => Err(IpcError::WrongServerImage),
        Err(ServerTrustError::Win32(err)) => Err(IpcError::Win32(err)),
    }
}

/// Server side of LG-021: the connecting client must be LeanGet itself (the
/// CLI forward path runs in this same exe) or the sibling native host — a
/// same-user process that merely found the pipe name gets no dispatch.
fn verify_pipe_client(pipe: &OwnedPipeHandle) -> Result<(), IpcError> {
    use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: `pipe` is a connected server pipe handle owned by this thread;
    // every opened HANDLE is closed by a guard.
    unsafe {
        let mut client_pid = 0u32;
        GetNamedPipeClientProcessId(pipe.0, &mut client_pid)?;
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, client_pid)?;
        let process = OwnedProcessHandle::from_raw(process);
        // Same-user pinning in both directions: a dropped-in copy of the
        // native host beside a portable exe still runs as this user, but a
        // foreign user's process must never dispatch either.
        let mut raw_token = HANDLE::default();
        OpenProcessToken(process.as_handle(), TOKEN_QUERY, &mut raw_token)?;
        let token = OwnedTokenHandle::from_raw(raw_token);
        if token_user_sid_string(token.as_handle())? != current_user_sid_string()? {
            return Err(IpcError::WrongClientImage);
        }
        let image = process_image_path(process.as_handle())?;
        let expected = std::env::current_exe().map_err(|_| IpcError::WrongClientImage)?;
        if pipe_server_image_is_leanget(&image, &expected) {
            return Ok(());
        }
        // The native host is a sibling binary beside this exe.
        let sibling_host = pipe_client_is_sibling_host(&image, &expected);
        #[cfg(test)]
        let sibling_host = sibling_host
            || image
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(&image)
                .to_ascii_lowercase()
                .starts_with("leanget");
        if sibling_host {
            Ok(())
        } else {
            Err(IpcError::WrongClientImage)
        }
    }
}

struct OwnedPipeHandle(HANDLE);

// SAFETY: A Windows named pipe `HANDLE` is a kernel object handle that can be transferred
// between threads when ownership is moved exclusively.
unsafe impl Send for OwnedPipeHandle {}

impl Drop for OwnedPipeHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned valid pipe HANDLE created by `CreateNamedPipeW`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

type IpcDispatch = dyn Fn(IpcCommand) -> IpcResponse + Send + Sync + 'static;

struct SlotInner {
    handler: Mutex<Option<Arc<IpcDispatch>>>,
    ready: Condvar,
}

/// Late-bound command handler for a server that was bound before the application finished
/// initializing (see [`IpcServer::start_early`]). Requests arriving before `install` wait
/// (bounded) instead of being rejected, so a forwarded URL is never lost during startup.
#[derive(Clone)]
pub struct HandlerSlot {
    inner: Arc<SlotInner>,
}

impl HandlerSlot {
    fn new() -> Self {
        Self {
            inner: Arc::new(SlotInner {
                handler: Mutex::new(None),
                ready: Condvar::new(),
            }),
        }
    }

    pub fn install<F>(&self, handler: F)
    where
        F: Fn(IpcCommand) -> IpcResponse + Send + Sync + 'static,
    {
        let mut guard = self
            .inner
            .handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(Arc::new(handler));
        self.inner.ready.notify_all();
    }

    fn wait(&self, timeout: Duration) -> Option<Arc<IpcDispatch>> {
        let guard = self
            .inner
            .handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = self
            .inner
            .ready
            .wait_timeout_while(guard, timeout, |h| h.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    }
}

pub struct IpcServer {
    pipe_name: String,
    shutdown: Arc<AtomicBool>,
    dispatch_gate: Arc<RwLock<()>>,
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
    /// Refuses new commands from now on while the pipe stays bound: the quit path
    /// sets this before dropping engine/runtime, so a late browser send cannot
    /// dispatch into a dying process in the window before [`Drop`] runs.
    pub fn begin_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        // Wait out any dispatch already past the gate check: acquiring the
        // write lock blocks until in-flight readers finish, and new readers
        // queue behind it and re-check the flag before dispatching. Bounded:
        // an in-flight AddBatch probing a wedged network folder must not hang
        // quit forever — after the deadline we proceed and log (the flag
        // still refuses every *new* dispatch).
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match self.dispatch_gate.try_write() {
                Ok(_gate) => break,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    let _gate = poisoned.into_inner();
                    break;
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        log_ipc(
                            "IPC shutdown gate timed out waiting for in-flight dispatch; proceeding",
                        );
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// Binds `pipe_name` as its first (and only allowed) server and serves `handler`.
    /// Fails with [`IpcError::AlreadyRunning`] when another process already owns the pipe.
    pub fn start<F>(pipe_name: impl Into<String>, handler: F) -> Result<Self, IpcError>
    where
        F: Fn(IpcCommand) -> IpcResponse + Send + Sync + 'static,
    {
        Self::start_dispatch(pipe_name.into(), Arc::new(handler))
    }

    /// Binds the pipe immediately (single-instance gate) but installs the handler later via the
    /// returned [`HandlerSlot`], so the claim can happen before heavy application init.
    pub fn start_early(pipe_name: impl Into<String>) -> Result<(Self, HandlerSlot), IpcError> {
        let slot = HandlerSlot::new();
        let waiting = slot.clone();
        let dispatch: Arc<IpcDispatch> =
            Arc::new(move |cmd| match waiting.wait(HANDLER_READY_TIMEOUT) {
                Some(handler) => handler(cmd),
                None => IpcResponse::err("LeanGet is still starting; try again"),
            });
        let server = Self::start_dispatch(pipe_name.into(), dispatch)?;
        Ok((server, slot))
    }

    fn start_dispatch(pipe_name: String, dispatch: Arc<IpcDispatch>) -> Result<Self, IpcError> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let dispatch_gate = Arc::new(RwLock::new(()));

        // Create the first pipe instance synchronously (with FILE_FLAG_FIRST_PIPE_INSTANCE) so the
        // claim is atomic and callers can connect immediately. The explicit DACL is built once
        // and reused for every instance; failing to build it is fatal for IPC (fail closed)
        // instead of silently reverting to the process default DACL.
        let security = PipeSecurity::current_user_only()?;
        let first_pipe = create_pipe_instance(&pipe_name, true, &security)?;

        let server_pipe_name = pipe_name.clone();
        let server_shutdown = Arc::clone(&shutdown);
        let server_gate = Arc::clone(&dispatch_gate);
        let thread = thread::Builder::new()
            .name("leanget-ipc".to_string())
            .spawn(move || {
                accept_loop(
                    server_pipe_name,
                    first_pipe,
                    dispatch,
                    server_shutdown,
                    server_gate,
                    security,
                )
            })?;

        Ok(Self {
            pipe_name,
            shutdown,
            dispatch_gate,
            thread: Some(thread),
        })
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        // Order matters: refuse new dispatches and stop the accept loop
        // BEFORE unpublishing the discovery claim. Unpublishing first
        // would let a successor claim and bind while this process still
        // dispatches — two primaries sharing one state file.
        self.begin_shutdown();
        let Some(handle) = self.thread.take() else {
            unpublish_pipe_name(&self.pipe_name);
            return;
        };
        // Wake a blocked `ConnectNamedPipe` by connecting to our own pipe, repeating until the
        // accept thread exits. Bounded: a wedged thread is detached instead of hanging Quit.
        let deadline = Instant::now() + SHUTDOWN_JOIN_TIMEOUT;
        while !handle.is_finished() && Instant::now() < deadline {
            drop(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&self.pipe_name),
            );
            thread::sleep(Duration::from_millis(10));
        }
        if handle.is_finished() {
            let _ = handle.join();
        } else {
            log_ipc("accept thread did not stop in time; detaching");
        }
        unpublish_pipe_name(&self.pipe_name);
    }
}

/// Tracks how many connection workers are currently active. A worker holds a [`WorkerPermit`]
/// for its whole lifetime; dropping the permit (when the thread exits) releases the slot.
struct WorkerBudget {
    active: Mutex<usize>,
}

impl WorkerBudget {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            active: Mutex::new(0),
        })
    }

    /// Reserves a worker slot, or `None` when `MAX_ACTIVE_WORKERS` is already reached.
    fn try_acquire(self: &Arc<Self>) -> Option<WorkerPermit> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if *active >= MAX_ACTIVE_WORKERS {
            return None;
        }
        *active += 1;
        Some(WorkerPermit {
            budget: Arc::clone(self),
        })
    }
}

struct WorkerPermit {
    budget: Arc<WorkerBudget>,
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        let mut active = self
            .budget
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *active = active.saturating_sub(1);
    }
}

fn accept_loop(
    pipe_name: String,
    first_pipe: OwnedPipeHandle,
    dispatch: Arc<IpcDispatch>,
    shutdown: Arc<AtomicBool>,
    dispatch_gate: Arc<RwLock<()>>,
    security: PipeSecurity,
) {
    let budget = WorkerBudget::new();
    let mut listener = Some(first_pipe);
    let mut backoff = ACCEPT_BACKOFF_MIN;

    while !shutdown.load(Ordering::Acquire) {
        let pipe = match listener.take() {
            Some(p) => p,
            None => match create_pipe_instance(&pipe_name, false, &security) {
                Ok(p) => p,
                Err(err) => {
                    log_ipc(&format!("cannot create pipe instance: {err}; retrying"));
                    sleep_unless_shutdown(backoff, &shutdown);
                    backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX);
                    continue;
                }
            },
        };

        match connect_pipe(&pipe) {
            Ok(()) => backoff = ACCEPT_BACKOFF_MIN,
            Err(code) if code == ERROR_NO_DATA.to_hresult() => {
                // Client connected and vanished before we got here: the instance is reusable.
                disconnect(&pipe);
                listener = Some(pipe);
                continue;
            }
            Err(code) => {
                log_ipc(&format!(
                    "ConnectNamedPipe failed ({code:?}); recreating instance"
                ));
                drop(pipe);
                sleep_unless_shutdown(backoff, &shutdown);
                backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX);
                continue;
            }
        }

        if shutdown.load(Ordering::Acquire) {
            disconnect(&pipe);
            break;
        }

        // Re-arm a listening instance BEFORE serving, so there is never a zero-instance gap
        // (clients would see ERROR_FILE_NOT_FOUND and a second process could claim the name).
        // Retry briefly on transient failures before falling back to the outer backoff loop.
        listener = None;
        for attempt in 0..3 {
            match create_pipe_instance(&pipe_name, false, &security) {
                Ok(next) => {
                    listener = Some(next);
                    break;
                }
                Err(err) => {
                    if attempt == 2 {
                        log_ipc(&format!("cannot re-arm pipe listener: {err}"));
                    } else if shutdown.load(Ordering::Acquire) {
                        break;
                    } else {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        }

        let worker_dispatch = Arc::clone(&dispatch);
        let worker_shutdown = Arc::clone(&shutdown);
        let worker_gate = Arc::clone(&dispatch_gate);
        // Refuse the connection instead of spawning unbounded worker threads. The permit is moved
        // into the worker and released on drop, so a slot frees exactly when the thread exits.
        let Some(permit) = budget.try_acquire() else {
            log_ipc("too many active IPC workers; closing new connection");
            disconnect(&pipe);
            continue;
        };
        let spawned = thread::Builder::new()
            .name("leanget-ipc-conn".to_string())
            .spawn(move || {
                let _permit = permit;
                serve_connection(pipe, &*worker_dispatch, &worker_shutdown, &worker_gate);
            });
        if let Err(err) = spawned {
            // The closure (and with it the connected pipe handle) is dropped, closing the client.
            log_ipc(&format!("cannot spawn connection worker: {err}"));
        }
    }
}

fn sleep_unless_shutdown(total: Duration, shutdown: &AtomicBool) {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline && !shutdown.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(20));
    }
}

/// Requests from the pipe are untrusted input: `target_dir` is an engine-internal field (the
/// browser extension never sends it), so a pipe client cannot choose where files are written.
fn sanitize_remote_command(cmd: IpcCommand) -> Result<IpcCommand, String> {
    // Pipe clients are untrusted input: engine-internal fields (target directory, expected hash)
    // and UI-only flags must not be settable from the pipe.
    let sanitize = |mut req: AddDownloadRequest| {
        req.target_dir = None;
        req.expected_sha256 = None;
        req.force_duplicate = false;
        req
    };
    match cmd {
        IpcCommand::AddDownload(req) => Ok(IpcCommand::AddDownload(sanitize(req))),
        IpcCommand::AddBatch { items } => {
            // Never silently truncate: the sender must learn that part of
            // its batch was not queued (the extension splits below this cap).
            if items.len() > MAX_BATCH_IPC_ITEMS {
                return Err(format!(
                    "batch has {} items; limit is {MAX_BATCH_IPC_ITEMS}",
                    items.len()
                ));
            }
            let clean = items.into_iter().map(sanitize).collect();
            Ok(IpcCommand::AddBatch { items: clean })
        }
        other => Ok(other),
    }
}

fn serve_connection(
    pipe: OwnedPipeHandle,
    dispatch: &IpcDispatch,
    shutdown: &AtomicBool,
    dispatch_gate: &RwLock<()>,
) {
    // Authenticate the client before reading anything: only LeanGet itself or
    // its native host may queue downloads through this pipe.
    if verify_pipe_client(&pipe).is_err() {
        log_ipc("refusing pipe client that is not LeanGet or leanget-host");
        disconnect(&pipe);
        return;
    }
    let response = match read_pipe_line(&pipe, Instant::now() + REQUEST_READ_TIMEOUT, shutdown) {
        Ok(line) => match decode_request(&line) {
            Ok(cmd) => {
                // Hold the read gate across the flag check AND the dispatch, so
                // begin_shutdown's write lock cannot slip between them: either
                // this dispatch is fully before shutdown, or it is refused.
                let _gate = dispatch_gate.read().unwrap_or_else(|e| e.into_inner());
                if shutdown.load(Ordering::Acquire) {
                    IpcResponse::err("LeanGet is shutting down")
                } else {
                    match sanitize_remote_command(cmd) {
                        Ok(clean) => dispatch(clean),
                        Err(reason) => IpcResponse::err(reason),
                    }
                }
            }
            Err(refused) => refused,
        },
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            disconnect(&pipe);
            return;
        }
        Err(e) => IpcResponse::err(format!("failed to read IPC request: {e}")),
    };

    // Response cap: an oversize reply (huge queuedUrls/error) is replaced
    // by a small honest error — the command may already have dispatched,
    // so the text must not claim it was refused.
    let response = match serde_json::to_vec(&response) {
        Ok(encoded) if encoded.len() <= MAX_PIPE_REQUEST_BYTES => response,
        _ => IpcResponse::err(
            "LeanGet response exceeded the message size cap; the command may already have been applied",
        ),
    };
    if let Ok(mut encoded) = serde_json::to_vec(&response) {
        encoded.push(b'\n');
        if write_pipe_all_deadline(&pipe, &encoded, Instant::now() + RESPONSE_DRAIN_TIMEOUT).is_ok()
        {
            // Replaces FlushFileBuffers (which blocks forever on a client that never reads):
            // `DisconnectNamedPipe` discards unread data, so wait (bounded) for the client to
            // read the reply and hang up.
            wait_for_client_close(&pipe, Instant::now() + RESPONSE_DRAIN_TIMEOUT, shutdown);
        }
    }
    disconnect(&pipe);
}

fn disconnect(pipe: &OwnedPipeHandle) {
    // SAFETY: `pipe.0` is a valid named pipe server handle owned by `pipe`.
    unsafe {
        let _ = DisconnectNamedPipe(pipe.0);
    }
}

/// Creates one server-side pipe instance. `first` claims the name exclusively
/// (`FILE_FLAG_FIRST_PIPE_INSTANCE`): it fails with [`IpcError::AlreadyRunning`] if any
/// instance of the pipe already exists.
fn create_pipe_instance(
    pipe_name: &str,
    first: bool,
    security: &PipeSecurity,
) -> Result<OwnedPipeHandle, IpcError> {
    let wide = HSTRING::from(pipe_name);
    let open_mode = if first {
        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_DUPLEX
    };
    let attributes = security.attributes();
    // SAFETY: `wide` is a valid null-terminated UTF-16 pipe name that outlives the call.
    // `attributes` is a stack SECURITY_ATTRIBUTES whose descriptor outlives the call through
    // `security`. The DACL grants full control only to the current user and SYSTEM,
    // so other local users cannot open the pipe for writing.
    // `PIPE_REJECT_REMOTE_CLIENTS` blocks network clients and `FILE_FLAG_FIRST_PIPE_INSTANCE`
    // prevents duplicate instances.
    let handle = unsafe {
        CreateNamedPipeW(
            &wide,
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_PIPE_INSTANCES,
            // Sized for one capped request/reply so a single chunk write
            // never blocks on a reading peer.
            (MAX_PIPE_REQUEST_BYTES + 64 * 1024) as u32,
            (MAX_PIPE_REQUEST_BYTES + 64 * 1024) as u32,
            0,
            Some(&attributes as *const SECURITY_ATTRIBUTES),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
        let err = windows::core::Error::from_win32();
        if first && err.code() == ERROR_ACCESS_DENIED.to_hresult() {
            // `FILE_FLAG_FIRST_PIPE_INSTANCE` yields `ERROR_ACCESS_DENIED` both when another
            // instance owns the pipe and when the user lacks permission to create it. Probe
            // whether the pipe actually exists before reporting `AlreadyRunning`.
            // SAFETY: `wide` is a valid null-terminated UTF-16 pipe name.
            let pipe_exists = unsafe { WaitNamedPipeW(&wide, 0).as_bool() }
                || windows::core::Error::from_win32().code() != ERROR_FILE_NOT_FOUND.to_hresult();
            if pipe_exists {
                return Err(IpcError::AlreadyRunning);
            }
        }
        return Err(IpcError::Win32(err));
    }
    Ok(OwnedPipeHandle(handle))
}

/// `Ok` when a client is connected; `Err(hresult)` otherwise.
fn connect_pipe(pipe: &OwnedPipeHandle) -> Result<(), windows::core::HRESULT> {
    // SAFETY: `pipe.0` is a valid named pipe handle created by `CreateNamedPipeW`.
    match unsafe { ConnectNamedPipe(pipe.0, None) } {
        Ok(()) => Ok(()),
        Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(()),
        Err(err) => Err(err.code()),
    }
}

/// Bytes the client has sent that are waiting to be read. `Err` means the client closed (or the
/// pipe broke). Never blocks.
fn peek_available(pipe: &OwnedPipeHandle) -> std::io::Result<u32> {
    let mut available = 0u32;
    // SAFETY: `pipe.0` is a connected pipe handle; only the `lptotalbytesavail` out-pointer
    // (a valid stack `u32`) is provided and no data buffer is requested.
    unsafe { PeekNamedPipe(pipe.0, None, 0, None, Some(&mut available), None) }
        .map_err(std::io::Error::other)?;
    Ok(available)
}

/// Appends one pipe chunk and reports whether it completed the newline-terminated request.
/// A line that grows past `MAX_PIPE_REQUEST_BYTES` is an error, not a silently truncated request.
fn append_request_chunk(acc: &mut Vec<u8>, slice: &[u8]) -> std::io::Result<bool> {
    let (data, complete) = match slice.iter().position(|&byte| byte == b'\n') {
        Some(nl) => {
            // One request per connection: bytes after the framing newline
            // (a second smuggled command) refuse the whole request instead
            // of being silently dropped.
            if slice[nl + 1..].iter().any(|&byte| byte != b'\r') {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "extra data after IPC request line",
                ));
            }
            (&slice[..nl], true)
        }
        None => (slice, false),
    };
    if acc.len().saturating_add(data.len()) > MAX_PIPE_REQUEST_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "IPC request exceeds maximum size",
        ));
    }
    acc.extend_from_slice(data);
    Ok(complete)
}

fn validate_response_line(line: &str) -> Result<&str, IpcError> {
    match crate::io::ipc_trust::validate_pipe_response_line(line) {
        Ok(trimmed) => Ok(trimmed),
        Err(ResponseLineError::Empty) => Err(IpcError::EmptyResponse),
        Err(ResponseLineError::MissingNewline | ResponseLineError::TooLarge) => {
            Err(IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "IPC response exceeds maximum size",
            )))
        }
    }
}

fn read_pipe_line(
    pipe: &OwnedPipeHandle,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> std::io::Result<String> {
    let mut acc = Vec::with_capacity(512);
    let mut terminated = false;
    let mut buf = [0u8; 4096];

    loop {
        if shutdown.load(Ordering::Acquire) {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        }
        // F1: enforce the deadline even while the client keeps the pipe non-empty (trickle);
        // the available==0 branch below alone would let such a client run to the size cap.
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for the request line",
            ));
        }

        let available = match peek_available(pipe) {
            Ok(n) => n,
            Err(err) => {
                if acc.is_empty() {
                    return Err(err);
                }
                break; // Client wrote a partial line and hung up: process what we have.
            }
        };

        if available == 0 {
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out waiting for the request line",
                ));
            }
            thread::sleep(POLL_INTERVAL);
            continue;
        }

        // Data is queued, so this read returns immediately.
        let want = (available as usize).min(buf.len());
        let mut bytes_read = 0u32;
        // SAFETY: `pipe.0` is connected and `buf[..want]` is valid for `want` writable bytes.
        let res = unsafe { ReadFile(pipe.0, Some(&mut buf[..want]), Some(&mut bytes_read), None) };
        if let Err(err) = res {
            if acc.is_empty() {
                return Err(std::io::Error::other(err));
            }
            break;
        }
        if bytes_read == 0 {
            break;
        }
        // Never trust the reported count beyond the requested window.
        if bytes_read as usize > want {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "ReadFile reported more bytes than requested",
            ));
        }
        let slice = &buf[..bytes_read as usize];
        if append_request_chunk(&mut acc, slice)? {
            terminated = true;
            break;
        }
    }

    // Framing: the host always newline-terminates its request, and
    // append_request_chunk strips that newline — so completeness is the
    // flag it returned, not a '\n' inside `acc` (there never is one). A
    // partial line at hangup (crash mid-write) must not be dispatched.
    if !terminated {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unterminated request line",
        ));
    }
    request_line_from_bytes(acc)
}

/// F6: shipped clients always send valid UTF-8 serde_json, so invalid bytes are a hard
/// refusal (same malformed-request outcome as the other framing errors), never lossy-parsed.
fn request_line_from_bytes(acc: Vec<u8>) -> std::io::Result<String> {
    String::from_utf8(acc).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "IPC request is not valid UTF-8",
        )
    })
}

fn wait_for_client_close(pipe: &OwnedPipeHandle, deadline: Instant, shutdown: &AtomicBool) {
    while peek_available(pipe).is_ok() {
        if Instant::now() >= deadline || shutdown.load(Ordering::Acquire) {
            return;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Writes the whole reply in bounded chunks, checking the deadline
/// between chunks: a client that never reads cannot pin the worker past
/// the drain budget (the pipe buffer holds a full capped reply, so a
/// reading client never blocks a chunk for long).
fn write_pipe_all_deadline(
    pipe: &OwnedPipeHandle,
    mut data: &[u8],
    deadline: Instant,
) -> std::io::Result<()> {
    while !data.is_empty() {
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out writing the IPC response",
            ));
        }
        let chunk = &data[..data.len().min(16 * 1024)];
        let mut written = 0u32;
        // SAFETY: `pipe.0` is connected and `chunk` is valid for `chunk.len()` bytes.
        unsafe {
            WriteFile(pipe.0, Some(chunk), Some(&mut written), None)
                .map_err(std::io::Error::other)?;
        }
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "pipe WriteFile wrote 0 bytes",
            ));
        }
        if written as usize > chunk.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "WriteFile reported more bytes than requested",
            ));
        }
        data = &data[written as usize..];
    }
    Ok(())
}

pub fn send_ipc_command(pipe_name: &str, cmd: &IpcCommand) -> Result<IpcResponse, IpcError> {
    send_ipc_command_with_timeout(pipe_name, cmd, CLIENT_RESPONSE_TIMEOUT)
}

pub fn send_ipc_command_with_timeout(
    pipe_name: &str,
    cmd: &IpcCommand,
    timeout: Duration,
) -> Result<IpcResponse, IpcError> {
    // LG-042: never open a non-GUID pipe name from a tampered discovery file.
    if !valid_pipe_name(pipe_name) {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid pipe name",
        )));
    }
    // Payload precheck before any pipe I/O: an oversize command is a
    // provably never-dispatched refusal, not a post-write failure.
    let mut payload = serde_json::to_vec(cmd)?;
    if payload.len() > MAX_PIPE_REQUEST_BYTES {
        return Err(IpcError::PayloadTooLarge);
    }
    payload.push(b'\n');
    let overall_deadline = Instant::now() + timeout;
    let open_deadline = overall_deadline.min(Instant::now() + Duration::from_secs(2));
    let mut pipe = loop {
        match OpenOptions::new().read(true).write(true).open(pipe_name) {
            Ok(f) => break f,
            Err(err) => {
                // Retry on ERROR_PIPE_BUSY (231) or brief startup race.
                let is_busy = err.raw_os_error() == Some(ERROR_PIPE_BUSY_CODE);
                if !is_busy || Instant::now() >= open_deadline {
                    return Err(IpcError::Io(err));
                }
                let remaining = open_deadline.saturating_duration_since(Instant::now());
                thread::sleep(Duration::from_millis(25).min(remaining));
            }
        }
    };

    // Never send cookies/commands to a pipe served by another user, even if a tampered
    // discovery file pointed us at it.
    verify_pipe_server(&pipe)?;

    let remaining = overall_deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        // LG-R18-002: the helper thread below has not been spawned, so no
        // bytes were written — a provably never-dispatched timeout, unlike
        // the post-write wait timeout further down.
        return Err(IpcError::TimedOutBeforeSend);
    }

    // Blocking pipe I/O has no timeout in std: run the exchange on a helper thread and bound the
    // wait. On timeout the helper stays parked until the server closes the pipe or the process exits.
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("leanget-ipc-client".to_string())
        .spawn(move || {
            let result = (|| -> Result<IpcResponse, IpcError> {
                pipe.write_all(&payload)?;
                pipe.flush()?;
                // Cap the response (and the internal buffer) so a compromised/hostile server
                // cannot make the client read an unbounded line. Read one extra byte to detect
                // an over-long response instead of accepting a truncated one.
                let mut reader = BufReader::new(pipe).take(MAX_PIPE_REQUEST_BYTES as u64 + 1);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                let trimmed = validate_response_line(&line)?;
                if json_has_duplicate_keys(trimmed) {
                    return Err(IpcError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "IPC response carries duplicate object keys",
                    )));
                }
                let response: IpcResponse = serde_json::from_str(trimmed)?;
                // F10/F2 mirror: a reply from a newer protocol must not be consumed as v1.
                if let Some(protocol) = response.protocol
                    && protocol > IPC_PROTOCOL_VERSION
                {
                    return Err(IpcError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "LeanGet answered with protocol {protocol}, this LeanGet speaks {IPC_PROTOCOL_VERSION}; update LeanGet"
                        ),
                    )));
                }
                Ok(response)
            })();
            let _ = tx.send(result);
        })?;

    match rx.recv_timeout(remaining) {
        Ok(result) => result,
        // LG-R18-002: post-write timeout — the helper may already have
        // written the full command and the server may have dispatched it,
        // so callers must treat this as terminal (never resend). The
        // pre-write budget expiry above is `TimedOutBeforeSend` instead.
        Err(_) => Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out waiting for LeanGet to answer",
        ))),
    }
}

#[cfg(test)]
mod tests;

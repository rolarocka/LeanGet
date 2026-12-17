//! Per-user Named Pipe IPC between `leanget.exe`, `leanget-host.exe` and the CLI.
//!
//! Trust model (LG-021): the pipe name is a per-start GUID published through a per-user
//! discovery file (`%LOCALAPPDATA%\LeanGet\ipc-pipe`, ACL-protected), the pipe DACL grants
//! the current user only, and clients verify both the server process SID *and* that the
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
    ERROR_SUCCESS, FALSE, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
};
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
use windows::core::{HSTRING, PWSTR};

use crate::core::log_redact::redact_log_text;
use crate::core::model::AddDownloadRequest;

pub use crate::io::ipc_trust::PIPE_NAME_PREFIX;
pub use crate::io::ipc_trust::valid_pipe_name;
use crate::io::ipc_trust::{
    OwnedProcessHandle, OwnedTokenHandle, ResponseLineError, ServerTrustError,
    current_token_owner_sid_string, current_user_sid_string, pipe_image_matches_expected,
    pipe_server_image_is_leanget, process_image_path, token_user_sid_string,
};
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
    #[error("another LeanGet instance already owns the IPC pipe")]
    AlreadyRunning,
    #[error("the IPC pipe is served by a different user")]
    ForeignServer,
    #[error("the IPC pipe is not served by LeanGet")]
    WrongServerImage,
    #[error("the IPC pipe client is not LeanGet or its native host")]
    WrongClientImage,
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
    pub ok: bool,
    pub error: Option<String>,
    /// Protocol spoken by the answering app; `None` when an app older than 0.1.5 answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    /// Version of the answering app (`Cargo.toml`), shown by the extension popup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
}

impl IpcResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
            protocol: Some(IPC_PROTOCOL_VERSION),
            app_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            error: Some(msg.into()),
            ok: false,
            ..Self::ok()
        }
    }
}

/// Decodes one request line. A request that asks for a newer protocol than this app speaks is
/// refused with a message the extension can show, instead of being half-understood.
pub fn decode_request(line: &str) -> Result<IpcCommand, IpcResponse> {
    let value: serde_json::Value = serde_json::from_str(line.trim())
        .map_err(|e| IpcResponse::err(format!("invalid command JSON: {e}")))?;
    let requested = value
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(1);
    if requested > u64::from(IPC_PROTOCOL_VERSION) {
        return Err(IpcResponse::err(format!(
            "The browser extension needs a newer LeanGet (protocol {requested}, this LeanGet {} speaks {IPC_PROTOCOL_VERSION}). Update LeanGet.",
            env!("CARGO_PKG_VERSION")
        )));
    }
    serde_json::from_value::<IpcCommand>(value)
        .map_err(|e| IpcResponse::err(format!("invalid command JSON: {e}")))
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
    claim_pipe_name_at(&path, pipe_name)
}

fn claim_pipe_name_at(path: &Path, pipe_name: &str) -> std::io::Result<bool> {
    claim_pipe_name_with(path, |file| {
        file.write_all(pipe_name.as_bytes())?;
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
                // The file was created by this call, so remove the partial/empty claim. Otherwise
                // the next start would see `AlreadyExists` and fail to claim the pipe.
                drop(file);
                let _ = fs::remove_file(path);
                return Err(err);
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err),
    }
}

/// RB-06: creates the discovery file exclusively with an explicit protected DACL
/// (current user, SYSTEM, Administrators) instead of inheriting whatever ACL the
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
            GENERIC_WRITE.0,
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

/// RB-06: true only when the file's owner SID is the current process user.
fn file_is_owned_by_current_user(path: &Path) -> bool {
    let wide = HSTRING::from(path.as_os_str());
    let mut owner = windows::Win32::Security::PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is a valid UTF-16 path; the returned owner SID and security descriptor
    // are backed by one LocalAlloc allocation freed below.
    let code = unsafe {
        GetNamedSecurityInfoW(
            &wide,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut descriptor,
        )
    };
    if code != ERROR_SUCCESS {
        if !descriptor.is_invalid() {
            // SAFETY: descriptor was allocated by GetNamedSecurityInfoW.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            }
        }
        return false;
    }
    let mut sid_string = PWSTR::null();
    // SAFETY: `owner` points into the descriptor allocation, which is alive until freed below.
    let converted = unsafe { ConvertSidToStringSidW(owner, &mut sid_string) }.is_ok();
    let owner_string = if converted {
        // SAFETY: ConvertSidToStringSidW initialized `sid_string`; copy before freeing.
        let text = unsafe { sid_string.to_string() };
        // SAFETY: sid_string was allocated by ConvertSidToStringSidW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sid_string.0.cast())));
        }
        text.ok()
    } else {
        None
    };
    // SAFETY: descriptor was allocated by GetNamedSecurityInfoW; free it after all reads.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
    }
    let user_sid = current_user_sid_string().ok();
    let token_owner_sid = current_token_owner_sid_string().ok();
    owner_string.is_some_and(|owner| {
        owner_matches_current_token(&owner, user_sid.as_deref(), token_owner_sid.as_deref())
    })
}

/// True when `owner` names this process's identity. A file created without an explicit
/// owner gets the token owner: the user for a normal token, the Administrators group for
/// an elevated admin token (Windows Sandbox, "Run as administrator"). Both identities of
/// the current token are accepted; any other owner is foreign.
fn owner_matches_current_token(
    owner: &str,
    user_sid: Option<&str>,
    token_owner_sid: Option<&str>,
) -> bool {
    [user_sid, token_owner_sid]
        .into_iter()
        .flatten()
        .any(|sid| owner.eq_ignore_ascii_case(sid))
}

/// Length-capped discovery-file read: the file holds one short pipe name, so
/// anything larger is tampered/corrupt and must not be loaded whole.
fn read_discovery_capped(path: &Path) -> Option<String> {
    let bytes = crate::io::atomic_fs::read_capped(path, 4096)?;
    // RB-06: a tampered/replaced discovery file owned by another account must never
    // redirect the client to a foreign pipe, even if it happens to be readable.
    if !file_is_owned_by_current_user(path) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Reads and validates the published pipe name. `None` means missing, stale or tampered.
pub fn published_pipe_name() -> Option<String> {
    let raw = read_discovery_capped(&pipe_name_file()?)?;
    let name = raw.trim();
    valid_pipe_name(name).then(|| name.to_string())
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
pub fn unpublish_pipe_name(pipe_name: &str) {
    if let Some(path) = pipe_name_file() {
        unpublish_pipe_name_at(&path, pipe_name);
    }
}

fn unpublish_pipe_name_at(path: &Path, pipe_name: &str) {
    if read_discovery_capped(path).is_some_and(|raw| raw.trim() == pipe_name) {
        let _ = fs::remove_file(path);
    }
}

/// How long an invalid discovery file must be untouched before it is treated as a crash
/// artifact. A live claim writes its name immediately after `create_new`, so a real writer is
/// far below this age; requiring it avoids deleting a claim another process is still filling in.
const STALE_DISCOVERY_AGE: Duration = Duration::from_secs(2);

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
pub fn valid_claim_is_stale(pipe_name: &str) -> bool {
    match pipe_name_file() {
        Some(path) => valid_claim_is_stale_at(&path, pipe_name, std::time::SystemTime::now()),
        None => false,
    }
}

/// True when a pipe server is listening on `pipe_name` (or the name exists but is busy).
/// Any error other than "file not found" still means the name exists, matching the
/// `FILE_FLAG_FIRST_PIPE_INSTANCE` probe.
fn pipe_name_is_live(pipe_name: &str) -> bool {
    let wide = HSTRING::from(pipe_name);
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 pipe name.
    let waiting = unsafe { WaitNamedPipeW(&wide, 0).as_bool() };
    waiting
        || windows::core::Error::from_win32().code()
            != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult()
}

fn valid_claim_is_stale_at(path: &Path, pipe_name: &str, now: std::time::SystemTime) -> bool {
    let Some(first) = read_discovery_capped(path) else {
        return false;
    };
    if first.trim() != pipe_name {
        return false;
    }
    let old_enough = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= STALE_DISCOVERY_AGE);
    old_enough
        && read_discovery_capped(path).is_some_and(|second| second.trim() == pipe_name && second == first)
        // RB-12: a valid claim whose pipe is actually listening is never stale, whatever the
        // file's mtime granularity says (FAT/exFAT/SMB can round mtime down by up to 2 s).
        && !pipe_name_is_live(pipe_name)
}

fn discard_stale_discovery_file_at(path: &Path, min_age: Duration) -> bool {
    let Some(raw) = read_discovery_capped(path) else {
        return false;
    };
    if valid_pipe_name(raw.trim()) {
        return false;
    }
    let stale = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age >= min_age);
    stale && fs::remove_file(path).is_ok()
}

/// Security descriptor that lets only the current user (plus SYSTEM and Administrators) open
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

impl PipeSecurity {
    fn current_user_only() -> Result<Self, windows::core::Error> {
        // SAFETY: both OS allocations are owned by this scope; the SDDL descriptor is stored in
        // `self` and freed on drop, the SID string is freed immediately after copying.
        unsafe {
            let sid = current_user_sid_string()?;
            let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)(A;;GA;;;BA)"));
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
        let process = OwnedProcessHandle(process);
        // Same-user pinning in both directions: a dropped-in copy of the
        // native host beside a portable exe still runs as this user, but a
        // foreign user's process must never dispatch either.
        let mut raw_token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut raw_token)?;
        let token = OwnedTokenHandle(raw_token);
        if token_user_sid_string(token.0)? != current_user_sid_string()? {
            return Err(IpcError::WrongClientImage);
        }
        let image = process_image_path(process.0)?;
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
        unpublish_pipe_name(&self.pipe_name);
        self.shutdown.store(true, Ordering::Release);
        let Some(handle) = self.thread.take() else {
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
        listener = match create_pipe_instance(&pipe_name, false, &security) {
            Ok(next) => Some(next),
            Err(err) => {
                log_ipc(&format!("cannot re-arm pipe listener: {err}"));
                None
            }
        };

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

    if let Ok(mut encoded) = serde_json::to_vec(&response) {
        encoded.push(b'\n');
        if write_pipe_all(&pipe, &encoded).is_ok() {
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
    // `security`. The DACL grants full control only to the current user, SYSTEM and
    // Administrators, so other local users cannot open the pipe for writing.
    // `PIPE_REJECT_REMOTE_CLIENTS` blocks network clients and `FILE_FLAG_FIRST_PIPE_INSTANCE`
    // prevents duplicate instances.
    let handle = unsafe {
        CreateNamedPipeW(
            &wide,
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_PIPE_INSTANCES,
            64 * 1024,
            64 * 1024,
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
        Some(nl) => (&slice[..nl], true),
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
    Ok(String::from_utf8_lossy(&acc).into_owned())
}

fn wait_for_client_close(pipe: &OwnedPipeHandle, deadline: Instant, shutdown: &AtomicBool) {
    while peek_available(pipe).is_ok() {
        if Instant::now() >= deadline || shutdown.load(Ordering::Acquire) {
            return;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn write_pipe_all(pipe: &OwnedPipeHandle, mut data: &[u8]) -> std::io::Result<()> {
    while !data.is_empty() {
        let mut written = 0u32;
        // SAFETY: `pipe.0` is connected and `data` is valid for `data.len()` bytes.
        unsafe {
            WriteFile(pipe.0, Some(data), Some(&mut written), None)
                .map_err(std::io::Error::other)?;
        }
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "pipe WriteFile wrote 0 bytes",
            ));
        }
        if written as usize > data.len() {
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
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut pipe = loop {
        match OpenOptions::new().read(true).write(true).open(pipe_name) {
            Ok(f) => break f,
            Err(err) => {
                // Retry on ERROR_PIPE_BUSY (231) or brief startup race.
                let is_busy = err.raw_os_error() == Some(231);
                if !is_busy || Instant::now() >= deadline {
                    return Err(IpcError::Io(err));
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    };

    // Never send cookies/commands to a pipe served by another user, even if a tampered
    // discovery file pointed us at it.
    verify_pipe_server(&pipe)?;

    let mut payload = serde_json::to_vec(cmd)?;
    payload.push(b'\n');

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
                Ok(serde_json::from_str(trimmed)?)
            })();
            let _ = tx.send(result);
        })?;

    match rx.recv_timeout(CLIENT_RESPONSE_TIMEOUT) {
        Ok(result) => result,
        Err(_) => Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out waiting for LeanGet to answer",
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Security::Authorization::{
        ConvertStringSidToSidW, GetNamedSecurityInfoW, GetSecurityInfo, SE_FILE_OBJECT,
        SE_KERNEL_OBJECT,
    };
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, OWNER_SECURITY_INFORMATION,
        PSID,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING, READ_CONTROL,
    };

    /// Unique per-test pipe name so tests never touch the real `LeanGet.IPC` pipe.
    fn test_pipe_name(tag: &str) -> String {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        format!(
            r"\\.\pipe\LeanGet.IPC.Test.{}.{}.{}",
            std::process::id(),
            tag,
            SEQ.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn ok_handler(_cmd: IpcCommand) -> IpcResponse {
        IpcResponse::ok()
    }

    #[test]
    fn oversized_ipc_batch_is_rejected_not_truncated() {
        let items: Vec<AddDownloadRequest> = (0..=MAX_BATCH_IPC_ITEMS)
            .map(|i| AddDownloadRequest {
                url: format!("https://example.com/{i}.zip"),
                ..Default::default()
            })
            .collect();
        let err = sanitize_remote_command(IpcCommand::AddBatch { items })
            .expect_err("201 items must be refused whole, not cut to 200");
        assert!(err.contains("limit is 200"), "{err}");
        let at_cap: Vec<AddDownloadRequest> = (0..MAX_BATCH_IPC_ITEMS)
            .map(|i| AddDownloadRequest {
                url: format!("https://example.com/{i}.zip"),
                ..Default::default()
            })
            .collect();
        assert!(sanitize_remote_command(IpcCommand::AddBatch { items: at_cap }).is_ok());
    }

    #[test]
    fn valid_claim_is_stale_only_when_old_and_unchanged() {
        let path =
            std::env::temp_dir().join(format!("leanget-ipc-valid-claim-{}", std::process::id()));
        let name = format!("{PIPE_NAME_PREFIX}0123abcd");
        fs::write(&path, &name).expect("write claim");
        let modified = fs::metadata(&path)
            .expect("metadata")
            .modified()
            .expect("mtime");

        // A fresh claim may be a winner still binding its pipe: never stale.
        assert!(!valid_claim_is_stale_at(&path, &name, modified));
        assert!(!valid_claim_is_stale_at(
            &path,
            &name,
            modified + Duration::from_secs(1)
        ));
        // Clearly old and unchanged: stale.
        assert!(valid_claim_is_stale_at(
            &path,
            &name,
            modified + Duration::from_secs(3)
        ));
        // A different name, or changed content, is never stale for this caller.
        assert!(!valid_claim_is_stale_at(
            &path,
            "\\\\.\\pipe\\LeanGet.IPC.other",
            modified + Duration::from_secs(30)
        ));
        fs::write(&path, "garbage").expect("rewrite claim");
        assert!(!valid_claim_is_stale_at(
            &path,
            &name,
            modified + Duration::from_secs(30)
        ));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn worker_budget_bounds_active_workers_and_releases_on_drop() {
        let budget = WorkerBudget::new();
        let permits: Vec<WorkerPermit> = (0..MAX_ACTIVE_WORKERS)
            .map(|_| budget.try_acquire().expect("slot within the bound"))
            .collect();
        assert!(
            budget.try_acquire().is_none(),
            "the bound must reject an extra worker"
        );
        drop(permits);
        assert!(
            budget.try_acquire().is_some(),
            "dropping permits must free slots"
        );
    }

    #[test]
    fn current_user_sid_is_resolvable() {
        let sid = current_user_sid_string().expect("current user SID");
        assert!(sid.starts_with("S-1-"), "unexpected SID {sid}");
    }

    #[test]
    fn pipe_security_descriptor_is_created() {
        let security = PipeSecurity::current_user_only().expect("security descriptor");
        assert!(
            !security.descriptor.is_invalid(),
            "the pipe DACL must be a valid security descriptor"
        );
    }

    fn sid_from_string(text: &str) -> PSID {
        let mut sid = PSID::default();
        // SAFETY: the SID string is valid UTF-16; the allocation is freed by the caller.
        unsafe {
            ConvertStringSidToSidW(&HSTRING::from(text), &mut sid).expect("convert SID");
        }
        sid
    }

    /// Asserts the DACL grants GENERIC_ALL to exactly the current user, SYSTEM and
    /// Administrators, and that Everyone has no ACE.
    fn assert_pipe_dacl_aces(dacl: *mut ACL) {
        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` comes from GetSecurityInfo and outlives this call.
        unsafe {
            GetAclInformation(
                dacl,
                (&raw mut info).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
            .expect("ACL size information");
        }
        assert_eq!(info.AceCount, 3, "expected exactly three ACEs");

        let current = current_user_sid_string().expect("current SID");
        let expected = [
            sid_from_string(&current),
            sid_from_string("S-1-5-18"),     // NT AUTHORITY\SYSTEM
            sid_from_string("S-1-5-32-544"), // BUILTIN\Administrators
        ];
        let everyone = sid_from_string("S-1-1-0");
        let mut seen = [false; 3];

        for index in 0..info.AceCount {
            let mut ace_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: the index is below the ACE count reported for this ACL.
            unsafe {
                GetAce(dacl, index, &mut ace_ptr).expect("ACE");
            }
            let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
            assert_eq!(ace.Header.AceType, 0, "only ACCESS_ALLOWED ACEs expected");
            // The SDDL's GENERIC_ALL is mapped to the pipe's FILE_ALL_ACCESS when the
            // descriptor is attached to the object (0x001F_01FF).
            assert_eq!(
                ace.Mask, FILE_ALL_ACCESS.0,
                "each ACE must grant full pipe access"
            );

            let sid = PSID((&raw const ace.SidStart).cast_mut().cast());
            assert!(
                unsafe { EqualSid(sid, everyone) }.is_err(),
                "Everyone must not have an ACE on the pipe"
            );
            let mut matched = false;
            for (slot, wanted) in expected.iter().enumerate() {
                if unsafe { EqualSid(sid, *wanted) }.is_ok() {
                    seen[slot] = true;
                    matched = true;
                }
            }
            assert!(matched, "unexpected SID in the pipe DACL");
        }
        assert!(
            seen.iter().all(|matched| *matched),
            "missing current-user/SYSTEM/Administrators ACE"
        );

        for sid in expected.into_iter().chain([everyone]) {
            // SAFETY: these SIDs were allocated by ConvertStringSidToSidW above.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sid.0)));
            }
        }
    }

    #[test]
    fn live_pipe_dacl_is_current_user_system_administrators_only() {
        let pipe = test_pipe_name("dacl");
        let _server = IpcServer::start(pipe.clone(), ok_handler).expect("server");

        // READ_CONTROL is part of the GENERIC_ALL the DACL grants the current user.
        let handle = unsafe {
            CreateFileW(
                &HSTRING::from(pipe.as_str()),
                READ_CONTROL.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .expect("open pipe for READ_CONTROL");

        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let code = unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut dacl),
                None,
                Some(&mut descriptor),
            )
        };
        assert_eq!(code, ERROR_SUCCESS, "GetSecurityInfo failed");
        assert!(!dacl.is_null(), "the live pipe has no DACL");

        assert_pipe_dacl_aces(dacl);

        // SAFETY: both handles/allocations are owned by this test.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            let _ = CloseHandle(handle);
        }
    }

    #[test]
    fn generated_pipe_names_are_unique_and_valid() {
        let first = generate_pipe_name().expect("GUID pipe name");
        let second = generate_pipe_name().expect("GUID pipe name");
        assert_ne!(first, second);
        assert!(valid_pipe_name(&first), "{first}");
        assert!(valid_pipe_name(&second), "{second}");
        assert!(
            !valid_pipe_name(r"\\.\pipe\evil"),
            "foreign namespace rejected"
        );
        assert!(
            !valid_pipe_name(&format!("{PIPE_NAME_PREFIX}abc\n")),
            "control characters rejected"
        );
        assert!(
            !valid_pipe_name(&format!("{PIPE_NAME_PREFIX}abc123")),
            "short (non-GUID) suffixes are not published names (LG-021)"
        );
        assert!(pipe_server_image_is_leanget(
            "leanget.exe",
            Path::new(r"C:\app\leanget.exe")
        ));
        assert!(pipe_server_image_is_leanget(
            "LEANGET.EXE",
            Path::new(r"C:\app\leanget.exe")
        ));
        assert!(
            pipe_server_image_is_leanget(
                "leanget-632d0eb5927754bc.exe",
                Path::new(r"C:\app\leanget.exe")
            ),
            "cargo test harness binary"
        );
        assert!(!pipe_server_image_is_leanget(
            "evil.exe",
            Path::new(r"C:\app\leanget.exe")
        ));
        assert!(!pipe_server_image_is_leanget(
            "notleanget.exe",
            Path::new(r"C:\app\leanget.exe")
        ));
        assert!(!pipe_server_image_is_leanget(
            "leanget.exe.mui",
            Path::new(r"C:\app\leanget.exe")
        ));
        // LG-010 production path: exact expected path only (case/slashes normalized).
        assert!(pipe_image_matches_expected(
            r"C:\LeanGet\leanget.exe",
            Path::new(r"c:/leanget/LEANGET.EXE")
        ));
        assert!(pipe_image_matches_expected(
            r"\\?\C:\LeanGet\leanget.exe",
            Path::new(r"C:\LeanGet\leanget.exe")
        ));
        assert!(
            !pipe_image_matches_expected(
                r"C:\Temp\leanget.exe",
                Path::new(r"C:\LeanGet\leanget.exe")
            ),
            "same basename in another directory must not pass"
        );
        assert!(
            !pipe_image_matches_expected(
                r"C:\LeanGet\leanget-other.exe",
                Path::new(r"C:\LeanGet\leanget.exe")
            ),
            "a leanget-*.exe lookalike beside the real exe must not pass"
        );
    }

    #[test]
    fn pipe_client_sibling_host_matching_normalizes_case_slashes_and_verbatim_prefix() {
        let expected = Path::new(r"C:\Apps\LeanGet\leanget.exe");
        assert!(pipe_client_is_sibling_host(
            r"C:\Apps\LeanGet\leanget-host.exe",
            expected
        ));
        assert!(
            pipe_client_is_sibling_host(r"c:\apps\leanget\LEANGET-HOST.EXE", expected),
            "mixed ASCII case must match"
        );
        assert!(
            pipe_client_is_sibling_host("C:/Apps/LeanGet/leanget-host.exe", expected),
            "forward slashes must match"
        );
        assert!(
            pipe_client_is_sibling_host(r"\\?\C:\Apps\LeanGet\leanget-host.exe", expected),
            "extended-length prefix on the image must match"
        );
        assert!(
            pipe_client_is_sibling_host(
                r"C:\Apps\LeanGet\leanget-host.exe",
                Path::new(r"\\?\C:\Apps\LeanGet\leanget.exe")
            ),
            "extended-length prefix on the expected path must match"
        );
        assert!(
            !pipe_client_is_sibling_host(r"C:\Other\leanget-host.exe", expected),
            "host in a different directory must not pass"
        );
        assert!(
            !pipe_client_is_sibling_host(r"C:\Apps\LeanGet\leanget.exe", expected),
            "the app exe itself is not the sibling host"
        );
        assert!(
            !pipe_client_is_sibling_host(r"C:\Apps\LeanGet\evil.exe", expected),
            "a foreign exe in the same directory must not pass"
        );
        assert!(
            !pipe_client_is_sibling_host(
                r"C:\Apps\LeanGet\leanget-host.exe",
                Path::new("leanget.exe")
            ),
            "a bare expected name has no parent directory"
        );
        assert!(
            pipe_client_is_sibling_host(
                r"\\?\UNC\Server\Share\LeanGet\leanget-host.exe",
                Path::new(r"\\Server\Share\LeanGet\leanget.exe")
            ),
            "extended-length UNC prefix must normalize to the plain UNC path"
        );
        assert!(
            pipe_client_is_sibling_host(
                r"\\Server\Share\LeanGet\leanget-host.exe",
                Path::new(r"\\?\UNC\Server\Share\LeanGet\leanget.exe")
            ),
            "plain UNC image must match an extended-length UNC expected path"
        );
    }

    #[test]
    fn owner_check_accepts_user_and_token_owner_but_not_foreign_sids() {
        let user = "S-1-5-21-1-2-3-1001";
        let admins = "S-1-5-32-544";
        assert!(owner_matches_current_token(user, Some(user), Some(admins)));
        // Elevated admin token: Windows stamps the Administrators group as file owner.
        assert!(owner_matches_current_token(
            admins,
            Some(user),
            Some(admins)
        ));
        assert!(owner_matches_current_token(
            "s-1-5-32-544",
            Some(user),
            Some(admins)
        ));
        assert!(!owner_matches_current_token(
            "S-1-5-21-9-9-9-1001",
            Some(user),
            Some(admins)
        ));
        assert!(!owner_matches_current_token(admins, None, None));
    }

    #[test]
    fn token_owner_sid_is_available() {
        let owner = current_token_owner_sid_string().expect("token owner SID");
        assert!(owner.starts_with("S-1-"), "unexpected owner SID: {owner}");
    }

    #[test]
    fn discovery_claim_is_atomic_and_only_removes_its_own_name() {
        let dir = std::env::temp_dir().join(format!("leanget_ipc_claim_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("LeanGet").join("ipc-pipe");
        let first = r"\\.\pipe\LeanGet.IPC.aaaa";
        let second = r"\\.\pipe\LeanGet.IPC.bbbb";

        assert!(claim_pipe_name_at(&path, first).expect("first claim"));
        assert!(!claim_pipe_name_at(&path, second).expect("second claim"));
        assert_eq!(fs::read_to_string(&path).expect("read"), first);

        unpublish_pipe_name_at(&path, second);
        assert!(path.exists(), "a mismatched name must not remove the claim");
        unpublish_pipe_name_at(&path, first);
        assert!(!path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    // RB-06: the discovery file gets an explicit current-user-only DACL/owner instead of
    // inheriting the parent directory's ACL.
    #[test]
    fn discovery_claim_file_is_owned_by_current_user_with_a_private_dacl() {
        let dir =
            std::env::temp_dir().join(format!("leanget_ipc_claim_acl_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("LeanGet").join("ipc-pipe");
        let name = r"\\.\pipe\LeanGet.IPC.0123456789abcdef0123456789abcdef";
        assert!(claim_pipe_name_at(&path, name).expect("claim"));
        assert!(file_is_owned_by_current_user(&path));

        let wide = HSTRING::from(path.as_os_str());
        let mut owner = PSID::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `wide` is a valid NUL-terminated path; the returned SID/DACL/descriptor
        // are owned by the single allocation freed below.
        let code = unsafe {
            GetNamedSecurityInfoW(
                &wide,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                Some(&mut dacl),
                None,
                &mut descriptor,
            )
        };
        assert_eq!(code, ERROR_SUCCESS, "GetNamedSecurityInfoW failed");
        assert!(!dacl.is_null(), "the discovery file has no DACL");

        let current = sid_from_string(&current_user_sid_string().expect("current SID"));
        let token_owner = current_token_owner_sid_string()
            .ok()
            .map(|s| sid_from_string(&s));
        // SAFETY: all SIDs are valid allocations owned by this test for the comparisons.
        // A file created without an explicit owner gets the token owner (the user for
        // a normal token, BUILTIN\\Administrators for an elevated one, as on CI
        // runners), so either identity of the current token proves ownership — the
        // same rule `file_is_owned_by_current_user` applies in production (section 99).
        let owned_by_user = unsafe { EqualSid(owner, current) }.is_ok();
        let owned_by_token_owner = token_owner
            .as_ref()
            .is_some_and(|sid| unsafe { EqualSid(owner, *sid) }.is_ok());
        assert!(
            owned_by_user || owned_by_token_owner,
            "the discovery file must be owned by the current user or token owner"
        );
        assert_pipe_dacl_aces(dacl);

        // SAFETY: allocations/handles are owned by this test.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            let _ = LocalFree(Some(HLOCAL(current.0)));
            if let Some(sid) = token_owner {
                let _ = LocalFree(Some(HLOCAL(sid.0)));
            }
        }
        assert!(!file_is_owned_by_current_user(&dir.join("missing")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_discovery_write_removes_the_partial_claim() {
        let dir =
            std::env::temp_dir().join(format!("leanget_ipc_claim_fail_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("LeanGet").join("ipc-pipe");

        let err = claim_pipe_name_with(&path, |_file| Err(std::io::Error::other("disk full")))
            .expect_err("the failing writer must surface an error");
        assert_eq!(err.kind(), std::io::ErrorKind::Other);
        assert!(
            !path.exists(),
            "a failed claim must not leave a partial discovery file behind"
        );

        // The next startup can claim the same path instead of seeing a stale `AlreadyExists`.
        assert!(claim_pipe_name_at(&path, r"\\.\pipe\LeanGet.IPC.cccc").expect("retry claim"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_invalid_discovery_file_is_discarded_but_valid_claims_survive() {
        let dir = std::env::temp_dir().join(format!("leanget_ipc_stale_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("LeanGet").join("ipc-pipe");
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let age = |path: &Path, seconds: u64| {
            let file = OpenOptions::new().write(true).open(path).expect("open");
            file.set_modified(std::time::SystemTime::now() - Duration::from_secs(seconds))
                .expect("set mtime");
        };

        // A crash artifact: empty and old -> removed so the next start can claim.
        fs::write(&path, b"").expect("write empty");
        age(&path, 30);
        assert!(discard_stale_discovery_file_at(
            &path,
            Duration::from_secs(2)
        ));
        assert!(!path.exists());

        // A valid claim is never removed, no matter how old.
        fs::write(
            &path,
            r"\\.\pipe\LeanGet.IPC.0123456789abcdef0123456789abcdef",
        )
        .expect("write valid");
        age(&path, 3600);
        assert!(!discard_stale_discovery_file_at(
            &path,
            Duration::from_secs(2)
        ));
        assert!(path.exists());

        // A fresh invalid file may still be a claim being written right now; keep it.
        fs::write(&path, b"").expect("write fresh empty");
        assert!(!discard_stale_discovery_file_at(
            &path,
            Duration::from_secs(2)
        ));
        assert!(path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    fn connect_raw(pipe: &str) -> std::fs::File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe)
            .expect("raw client connects")
    }

    #[test]
    fn second_server_on_same_pipe_is_rejected() {
        let pipe = test_pipe_name("single");
        let _first = IpcServer::start(pipe.clone(), ok_handler).expect("first server");
        assert!(
            matches!(
                IpcServer::start(pipe, ok_handler),
                Err(IpcError::AlreadyRunning)
            ),
            "a second server must not be able to claim the same pipe name"
        );
    }

    #[test]
    fn early_server_holds_requests_until_handler_is_installed() {
        let pipe = test_pipe_name("early");
        let (_server, slot) = IpcServer::start_early(pipe.clone()).expect("early server");

        let client_pipe = pipe.clone();
        let client = thread::spawn(move || send_ipc_command(&client_pipe, &IpcCommand::ShowMain));
        thread::sleep(Duration::from_millis(300));
        assert!(
            !client.is_finished(),
            "a request arriving during startup must wait for the handler, not be rejected"
        );

        slot.install(ok_handler);
        let resp = client.join().expect("client thread").expect("response");
        assert_eq!(resp, IpcResponse::ok());
    }

    #[test]
    fn early_server_also_claims_the_pipe_exclusively() {
        let pipe = test_pipe_name("earlyexcl");
        let (_server, _slot) = IpcServer::start_early(pipe.clone()).expect("early server");
        assert!(matches!(
            IpcServer::start_early(pipe),
            Err(IpcError::AlreadyRunning)
        ));
    }

    #[test]
    fn pipe_clients_cannot_choose_internal_fields() {
        let pipe = test_pipe_name("targetdir");
        let received = Arc::new(Mutex::new(Vec::new()));
        let rec = Arc::clone(&received);
        let _server = IpcServer::start(pipe.clone(), move |cmd| {
            rec.lock().expect("lock").push(cmd);
            IpcResponse::ok()
        })
        .expect("server");

        let resp = send_ipc_command(
            &pipe,
            &IpcCommand::AddDownload(AddDownloadRequest {
                url: "https://example.com/a.bin".to_string(),
                target_dir: Some(std::path::PathBuf::from(r"C:\Windows\System32")),
                expected_sha256: Some("a".repeat(64)),
                force_duplicate: true,
                ..Default::default()
            }),
        )
        .expect("add_download");
        assert_eq!(resp, IpcResponse::ok());

        let log = received.lock().expect("lock");
        match &log[0] {
            IpcCommand::AddDownload(req) => {
                assert_eq!(req.url, "https://example.com/a.bin");
                assert!(
                    req.target_dir.is_none(),
                    "target_dir from the pipe must be dropped"
                );
                assert!(
                    req.expected_sha256.is_none(),
                    "expected_sha256 from the pipe must be dropped"
                );
                assert!(
                    !req.force_duplicate,
                    "force_duplicate from the pipe must be cleared"
                );
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn stalled_client_does_not_block_other_clients() {
        let pipe = test_pipe_name("stall");
        let _server = IpcServer::start(pipe.clone(), ok_handler).expect("server");

        // Connects and never sends a byte.
        let _stalled = connect_raw(&pipe);

        let resp =
            send_ipc_command(&pipe, &IpcCommand::Ping).expect("ping while another client stalls");
        assert_eq!(resp, IpcResponse::ok());
    }

    #[test]
    fn dropping_server_with_stalled_client_returns_promptly() {
        let pipe = test_pipe_name("dropstall");
        let server = IpcServer::start(pipe.clone(), ok_handler).expect("server");
        let _stalled = connect_raw(&pipe);
        // Let the server pick up the stalled connection.
        thread::sleep(Duration::from_millis(100));

        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            drop(server);
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "IpcServer::drop hung while a client was stalled"
        );
    }

    #[test]
    fn clients_that_connect_and_vanish_do_not_kill_the_server() {
        let pipe = test_pipe_name("vanish");
        let _server = IpcServer::start(pipe.clone(), ok_handler).expect("server");
        for _ in 0..8 {
            drop(OpenOptions::new().read(true).write(true).open(&pipe));
        }
        let resp =
            send_ipc_command(&pipe, &IpcCommand::Ping).expect("ping after vanishing clients");
        assert_eq!(resp, IpcResponse::ok());
    }

    #[test]
    fn ipc_round_trip_ping_and_add_download() {
        let pipe = format!(r"\\.\pipe\LeanGet.IPC.Test.{}", std::process::id());
        let received = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&received);

        let _server = IpcServer::start(pipe.clone(), move |cmd| {
            rec_clone.lock().expect("lock").push(cmd);
            IpcResponse::ok()
        })
        .expect("start server");

        let ping_resp = send_ipc_command(&pipe, &IpcCommand::Ping).expect("ping");
        assert_eq!(ping_resp, IpcResponse::ok());

        let add_resp = send_ipc_command(
            &pipe,
            &IpcCommand::AddDownload(AddDownloadRequest {
                url: "https://example.com/archive.zip".to_string(),
                filename: Some("archive.zip".to_string()),
                ..Default::default()
            }),
        )
        .expect("add_download");
        assert_eq!(add_resp, IpcResponse::ok());

        let log = received.lock().expect("lock");
        assert_eq!(log.len(), 2);
        assert!(matches!(log[0], IpcCommand::Ping));
        assert!(matches!(log[1], IpcCommand::AddDownload(_)));
    }

    #[test]
    fn requests_accept_the_version_field_and_refuse_a_newer_protocol() {
        assert!(matches!(
            decode_request(r#"{"cmd":"ping"}"#),
            Ok(IpcCommand::Ping)
        ));
        assert!(matches!(
            decode_request(r#"{"cmd":"ping","v":1}"#),
            Ok(IpcCommand::Ping)
        ));
        match decode_request(r#"{"cmd":"add_download","v":1,"url":"https://example.com/a.zip"}"#) {
            Ok(IpcCommand::AddDownload(req)) => assert_eq!(req.url, "https://example.com/a.zip"),
            other => panic!("unexpected {other:?}"),
        }

        let refused = decode_request(r#"{"cmd":"ping","v":99}"#).expect_err("newer protocol");
        assert!(!refused.ok);
        assert!(
            refused
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("Update LeanGet")
        );
        assert!(decode_request("not json").is_err());
    }

    #[test]
    fn replies_carry_protocol_and_version_and_old_replies_still_parse() {
        let json = serde_json::to_value(IpcResponse::ok()).expect("encode");
        assert_eq!(json["protocol"], IPC_PROTOCOL_VERSION);
        assert_eq!(json["app_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(IpcResponse::err("x").protocol, Some(IPC_PROTOCOL_VERSION));

        let old: IpcResponse =
            serde_json::from_str(r#"{"ok":true,"error":null}"#).expect("old reply");
        assert!(old.ok);
        assert_eq!(old.protocol, None);
    }

    #[test]
    fn request_lines_accept_max_plus_newline_and_reject_one_byte_more() {
        let mut exact = Vec::new();
        assert!(
            !append_request_chunk(&mut exact, &vec![b'a'; MAX_PIPE_REQUEST_BYTES])
                .expect("exactly at the cap is allowed")
        );
        assert!(append_request_chunk(&mut exact, b"\n").expect("newline completes it"));
        assert_eq!(exact.len(), MAX_PIPE_REQUEST_BYTES);

        let mut over = Vec::new();
        let err = append_request_chunk(&mut over, &vec![b'a'; MAX_PIPE_REQUEST_BYTES + 1])
            .expect_err("one byte over the cap");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(over.is_empty(), "the oversized payload is not stored");

        // The newline does not count against the payload cap.
        let mut acc = vec![b'x'; MAX_PIPE_REQUEST_BYTES];
        let err = append_request_chunk(&mut acc, b"y\n").expect_err("one payload byte over");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(
            acc.len(),
            MAX_PIPE_REQUEST_BYTES,
            "the oversized byte is not stored"
        );
    }

    #[test]
    fn response_lines_accept_max_plus_newline_and_reject_one_byte_more() {
        // Exactly at the payload cap plus the framing newline is a valid response.
        let at_cap = format!("{}\n", "x".repeat(MAX_PIPE_REQUEST_BYTES));
        assert_eq!(
            validate_response_line(&at_cap)
                .expect("exactly at the cap")
                .len(),
            MAX_PIPE_REQUEST_BYTES
        );

        // One payload byte over the cap is rejected, with or without the framing newline.
        let over = format!("{}\n", "x".repeat(MAX_PIPE_REQUEST_BYTES + 1));
        assert!(matches!(
            validate_response_line(&over),
            Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
        ));
        assert!(matches!(
            validate_response_line(&"x".repeat(MAX_PIPE_REQUEST_BYTES + 1)),
            Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
        ));

        // A payload at the cap without the framing newline is a truncated response.
        assert!(matches!(
            validate_response_line(&"x".repeat(MAX_PIPE_REQUEST_BYTES)),
            Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
        ));
        assert!(matches!(
            validate_response_line("{\"ok\":true}"),
            Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
        ));
        assert!(matches!(
            validate_response_line("\n"),
            Err(IpcError::EmptyResponse)
        ));
        assert_eq!(
            validate_response_line("{\"ok\":true}\n").expect("valid"),
            "{\"ok\":true}"
        );
    }
}

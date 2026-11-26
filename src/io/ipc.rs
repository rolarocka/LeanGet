use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_CONNECTED,
    FALSE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PWSTR};

use crate::core::model::AddDownloadRequest;

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\LeanGet.IPC";
const MAX_PIPE_REQUEST_BYTES: usize = 256 * 1024;

/// Upper bound on simultaneously connected clients (one pipe instance + one worker thread each).
const MAX_PIPE_INSTANCES: u32 = 16;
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
}

const MAX_BATCH_IPC_ITEMS: usize = 200;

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
}

impl IpcResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
        }
    }
}

fn log_ipc(msg: &str) {
    // Release builds have no console (`windows_subsystem = "windows"`); std ignores the missing handle.
    eprintln!("[leanget] ipc: {msg}");
}

struct OwnedTokenHandle(HANDLE);

// SAFETY: A Windows token `HANDLE` is a kernel object handle that can be transferred between
// threads when ownership is moved exclusively; this wrapper only closes it once on drop.
unsafe impl Send for OwnedTokenHandle {}

impl Drop for OwnedTokenHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was opened by `OpenProcessToken` and is owned by this wrapper.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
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

/// Returns the current process user's SID in string form (`S-1-5-...`) for the pipe DACL.
fn current_user_sid_string() -> Result<String, windows::core::Error> {
    // SAFETY: the token handle is owned by `OwnedTokenHandle`; the token-user buffer is sized
    // from the API's own length query; the returned SID string is freed with `LocalFree`.
    unsafe {
        let mut raw_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token)?;
        let token = OwnedTokenHandle(raw_token);

        let mut needed = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            return Err(windows::core::Error::from_win32());
        }
        let mut buffer = vec![0u8; needed as usize];
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )?;

        let user = buffer.as_ptr().cast::<TOKEN_USER>().read_unaligned();
        let mut sid_string = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid_string)?;
        let result = sid_string.to_string();
        let _ = LocalFree(Some(HLOCAL(sid_string.0.cast())));
        result.map_err(|_| windows::core::Error::from_win32())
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
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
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
    pub fn start_early(
        pipe_name: impl Into<String>,
    ) -> Result<(Self, HandlerSlot), IpcError> {
        let slot = HandlerSlot::new();
        let waiting = slot.clone();
        let dispatch: Arc<IpcDispatch> = Arc::new(move |cmd| match waiting.wait(HANDLER_READY_TIMEOUT)
        {
            Some(handler) => handler(cmd),
            None => IpcResponse::err("LeanGet is still starting; try again"),
        });
        let server = Self::start_dispatch(pipe_name.into(), dispatch)?;
        Ok((server, slot))
    }

    fn start_dispatch(pipe_name: String, dispatch: Arc<IpcDispatch>) -> Result<Self, IpcError> {
        let shutdown = Arc::new(AtomicBool::new(false));

        // Create the first pipe instance synchronously (with FILE_FLAG_FIRST_PIPE_INSTANCE) so the
        // claim is atomic and callers can connect immediately. The explicit DACL is built once
        // and reused for every instance; if it cannot be built we fall back to the process
        // default DACL rather than disabling IPC entirely.
        let security = match PipeSecurity::current_user_only() {
            Ok(security) => Some(security),
            Err(err) => {
                log_ipc(&format!(
                    "cannot build current-user pipe DACL ({err}); using process default"
                ));
                None
            }
        };
        let first_pipe = create_pipe_instance(&pipe_name, true, security.as_ref())?;

        let server_pipe_name = pipe_name.clone();
        let server_shutdown = Arc::clone(&shutdown);
        let thread = thread::Builder::new()
            .name("leanget-ipc".to_string())
            .spawn(move || {
                accept_loop(
                    server_pipe_name,
                    first_pipe,
                    dispatch,
                    server_shutdown,
                    security,
                )
            })?;

        Ok(Self {
            pipe_name,
            shutdown,
            thread: Some(thread),
        })
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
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

fn accept_loop(
    pipe_name: String,
    first_pipe: OwnedPipeHandle,
    dispatch: Arc<IpcDispatch>,
    shutdown: Arc<AtomicBool>,
    security: Option<PipeSecurity>,
) {
    let mut listener = Some(first_pipe);
    let mut backoff = ACCEPT_BACKOFF_MIN;

    while !shutdown.load(Ordering::Acquire) {
        let pipe = match listener.take() {
            Some(p) => p,
            None => match create_pipe_instance(&pipe_name, false, security.as_ref()) {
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
                log_ipc(&format!("ConnectNamedPipe failed ({code:?}); recreating instance"));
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
        listener = match create_pipe_instance(&pipe_name, false, security.as_ref()) {
            Ok(next) => Some(next),
            Err(err) => {
                log_ipc(&format!("cannot re-arm pipe listener: {err}"));
                None
            }
        };

        let worker_dispatch = Arc::clone(&dispatch);
        let worker_shutdown = Arc::clone(&shutdown);
        let spawned = thread::Builder::new()
            .name("leanget-ipc-conn".to_string())
            .spawn(move || serve_connection(pipe, &*worker_dispatch, &worker_shutdown));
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
fn sanitize_remote_command(cmd: IpcCommand) -> IpcCommand {
    match cmd {
        IpcCommand::AddDownload(mut req) => {
            req.target_dir = None;
            IpcCommand::AddDownload(req)
        }
        IpcCommand::AddBatch { items } => {
            let clean = items
                .into_iter()
                .take(MAX_BATCH_IPC_ITEMS)
                .map(|mut req| {
                    req.target_dir = None;
                    req
                })
                .collect();
            IpcCommand::AddBatch { items: clean }
        }
        other => other,
    }
}

fn serve_connection(pipe: OwnedPipeHandle, dispatch: &IpcDispatch, shutdown: &AtomicBool) {
    let response = match read_pipe_line(&pipe, Instant::now() + REQUEST_READ_TIMEOUT, shutdown) {
        Ok(line) => match serde_json::from_str::<IpcCommand>(line.trim()) {
            Ok(cmd) => dispatch(sanitize_remote_command(cmd)),
            Err(e) => IpcResponse::err(format!("invalid command JSON: {e}")),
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
    security: Option<&PipeSecurity>,
) -> Result<OwnedPipeHandle, IpcError> {
    let wide = HSTRING::from(pipe_name);
    let open_mode = if first {
        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_DUPLEX
    };
    let attributes = security.map(PipeSecurity::attributes);
    // SAFETY: `wide` is a valid null-terminated UTF-16 pipe name that outlives the call.
    // `attributes` (when present) is a stack SECURITY_ATTRIBUTES whose descriptor outlives the
    // call through `security`. The DACL grants full control only to the current user, SYSTEM and
    // Administrators, so other local users cannot open the pipe for writing. `PIPE_REJECT_REMOTE_CLIENTS`
    // blocks network clients and `FILE_FLAG_FIRST_PIPE_INSTANCE` prevents name squatting/duplicates.
    let handle = unsafe {
        CreateNamedPipeW(
            &wide,
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_PIPE_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            attributes
                .as_ref()
                .map(|attributes| attributes as *const SECURITY_ATTRIBUTES),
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
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
    Ok(available)
}

fn read_pipe_line(
    pipe: &OwnedPipeHandle,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> std::io::Result<String> {
    let mut acc = Vec::with_capacity(512);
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
                return Err(std::io::Error::from_raw_os_error(err.code().0));
            }
            break;
        }
        if bytes_read == 0 {
            break;
        }
        let slice = &buf[..bytes_read as usize];
        if let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') {
            acc.extend_from_slice(&slice[..nl_pos]);
            break;
        }
        acc.extend_from_slice(slice);
        if acc.len() >= MAX_PIPE_REQUEST_BYTES {
            break;
        }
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
                .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
        }
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "pipe WriteFile wrote 0 bytes",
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
                let mut reader = BufReader::new(pipe);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    return Err(IpcError::EmptyResponse);
                }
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
    fn pipe_clients_cannot_choose_the_target_directory() {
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
                ..Default::default()
            }),
        )
        .expect("add_download");
        assert_eq!(resp, IpcResponse::ok());

        let log = received.lock().expect("lock");
        match &log[0] {
            IpcCommand::AddDownload(req) => {
                assert_eq!(req.url, "https://example.com/a.bin");
                assert!(req.target_dir.is_none(), "target_dir from the pipe must be dropped");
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
}

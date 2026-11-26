use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::HSTRING;

use crate::core::model::AddDownloadRequest;

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\LeanGet.IPC";
const MAX_PIPE_REQUEST_BYTES: usize = 256 * 1024;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    AddDownload(AddDownloadRequest),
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

pub struct IpcServer {
    pipe_name: String,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
    pub fn start<F>(pipe_name: impl Into<String>, handler: F) -> Result<Self, IpcError>
    where
        F: Fn(IpcCommand) -> IpcResponse + Send + Sync + 'static,
    {
        let pipe_name = pipe_name.into();
        let shutdown = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);

        // Create the first pipe instance synchronously so callers can connect immediately.
        let first_pipe = create_pipe_instance(&pipe_name)?;

        let server_pipe_name = pipe_name.clone();
        let server_shutdown = Arc::clone(&shutdown);

        let thread = thread::Builder::new()
            .name("leanget-ipc".to_string())
            .spawn(move || {
                // Keep a single pipe instance alive across requests so back-to-back callers
                // never hit a zero-instance gap (`ERROR_FILE_NOT_FOUND`).
                let mut pipe_opt = Some(first_pipe);
                while !server_shutdown.load(Ordering::Acquire) {
                    let pipe = match pipe_opt.as_ref() {
                        Some(p) => p,
                        None => match create_pipe_instance(&server_pipe_name) {
                            Ok(p) => {
                                pipe_opt = Some(p);
                                match pipe_opt.as_ref() {
                                    Some(p) => p,
                                    None => break,
                                }
                            }
                            Err(_) => break,
                        },
                    };

                    if !connect_pipe(pipe) {
                        pipe_opt = None;
                        continue;
                    }

                    if server_shutdown.load(Ordering::Acquire) {
                        // SAFETY: `pipe.0` is a connected named pipe handle.
                        unsafe {
                            let _ = DisconnectNamedPipe(pipe.0);
                        }
                        break;
                    }

                    let response = match read_pipe_line(pipe) {
                        Ok(line) => match serde_json::from_str::<IpcCommand>(line.trim()) {
                            Ok(cmd) => handler(cmd),
                            Err(e) => IpcResponse::err(format!("invalid command JSON: {e}")),
                        },
                        Err(e) => IpcResponse::err(format!("failed to read IPC request: {e}")),
                    };

                    if let Ok(mut encoded) = serde_json::to_vec(&response) {
                        encoded.push(b'\n');
                        let _ = write_pipe_all(pipe, &encoded);
                        // SAFETY: `pipe.0` is a connected named pipe handle.
                        unsafe {
                            let _ = FlushFileBuffers(pipe.0);
                        }
                    }

                    // SAFETY: `pipe.0` is a valid connected named pipe handle.
                    unsafe {
                        let _ = DisconnectNamedPipe(pipe.0);
                    }
                }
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
        // Unblock `ConnectNamedPipe` by opening a dummy connection to our own pipe.
        let _ = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.pipe_name);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn create_pipe_instance(pipe_name: &str) -> Result<OwnedPipeHandle, IpcError> {
    let wide = HSTRING::from(pipe_name);
    // SAFETY: `wide` is a valid null-terminated UTF-16 pipe name; default security descriptor
    // restricts access to the current user / creator session, and `PIPE_REJECT_REMOTE_CLIENTS`
    // blocks network clients.
    let handle = unsafe {
        CreateNamedPipeW(
            &wide,
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            4,
            64 * 1024,
            64 * 1024,
            0,
            None,
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
        return Err(IpcError::Win32(windows::core::Error::from_win32()));
    }
    Ok(OwnedPipeHandle(handle))
}

fn connect_pipe(pipe: &OwnedPipeHandle) -> bool {
    // SAFETY: `pipe.0` is a valid named pipe handle created by `CreateNamedPipeW`.
    match unsafe { ConnectNamedPipe(pipe.0, None) } {
        Ok(()) => true,
        Err(err) => err.code() == ERROR_PIPE_CONNECTED.to_hresult(),
    }
}

fn read_pipe_line(pipe: &OwnedPipeHandle) -> std::io::Result<String> {
    let mut acc = Vec::with_capacity(512);
    let mut buf = [0u8; 4096];

    loop {
        let mut bytes_read = 0u32;
        // SAFETY: `pipe.0` is connected and `buf` is valid for `buf.len()` bytes.
        let res = unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut bytes_read), None) };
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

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

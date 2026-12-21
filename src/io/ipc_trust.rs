//! Shared IPC trust-gate primitives (RB-13).
//!
//! Both `leanget.exe` and the standalone `leanget-host.exe` include this file
//! directly (the host is deliberately not linked against the library crate).
//! Pipe-name validation, process-image normalization and the server-process
//! trust check therefore live in one place and cannot drift between the two
//! executables.

use std::path::Path;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA, HANDLE, HLOCAL, LocalFree,
    SetLastError,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    GetTokenInformation, PSID, TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
    TokenOwner, TokenUser,
};
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::PWSTR;

/// Prefix for this user's IPC pipe. The random suffix prevents another local user from
/// pre-creating (squatting) the name before LeanGet starts.
pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\LeanGet.IPC.";
/// Maximum payload size of one IPC request or response line (framing newline excluded).
pub const MAX_PIPE_RESPONSE_BYTES: usize = 256 * 1024;

/// Accepts only names in our own namespace with a 32-hex-digit GUID suffix - the only shape
/// `generate_pipe_name` publishes since LG-021 - so a tampered discovery file cannot
/// redirect the client to an arbitrary (or predictably squatted) pipe.
pub fn valid_pipe_name(name: &str) -> bool {
    name.strip_prefix(PIPE_NAME_PREFIX)
        .is_some_and(|suffix| suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Normalized form for process-image comparison (LG-010): no extended-length
/// prefix, forward slashes folded to backslashes, case folded.
pub fn normalize_image_path(path: &str) -> String {
    let trimmed = path.trim();
    // Extended-length prefixes: `\\?\UNC\server\share` denotes the plain
    // UNC path `\\server\share`; a plain `\\?\` prefix is simply dropped.
    let without_prefix = if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        format!(r"\\{}", &trimmed[8..])
    } else {
        trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed).to_string()
    };
    without_prefix.replace('/', "\\").to_ascii_lowercase()
}

/// Production check (LG-010): the serving process image must be exactly the expected
/// executable. A same-name binary in another directory, or a `leanget-*.exe`
/// lookalike beside it, does not match.
pub fn pipe_image_matches_expected(image_path: &str, expected: &Path) -> bool {
    normalize_image_path(image_path) == normalize_image_path(&expected.to_string_lossy())
}

/// Full gate used by the server-process verification (LG-021/LG-010). Outside tests the
/// exact-path check above is the only way in; the `leanget-<hash>.exe` basename shape is
/// the cargo test harness binary, whose name must pass under `cfg(test)` so IPC tests can
/// exercise the real client/server pair.
#[allow(unreachable_code, clippy::needless_bool)] // cfg(test) block below changes the result; newer clippy misses it
pub fn pipe_server_image_is_leanget(image_path: &str, expected: &Path) -> bool {
    if pipe_image_matches_expected(image_path, expected) {
        return true;
    }
    #[cfg(test)]
    {
        let base = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
        let lower = base.to_ascii_lowercase();
        lower == "leanget.exe"
            || (lower.starts_with("leanget-")
                && lower.ends_with(".exe")
                && lower.len() > "leanget-.exe".len())
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Why a response line from the pipe is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseLineError {
    MissingNewline,
    TooLarge,
    Empty,
}

/// Validates one newline-terminated IPC response line (LG-012): the framing newline is
/// not payload, so exactly `MAX_PIPE_RESPONSE_BYTES` of payload plus `\n` is valid while
/// one more payload byte (or a missing newline at the cap) is not.
pub fn validate_pipe_response_line(line: &str) -> Result<&str, ResponseLineError> {
    let Some(payload) = line.strip_suffix('\n') else {
        return Err(ResponseLineError::MissingNewline);
    };
    if payload.len() > MAX_PIPE_RESPONSE_BYTES {
        return Err(ResponseLineError::TooLarge);
    }
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err(ResponseLineError::Empty);
    }
    Ok(trimmed)
}

/// Trust-gate failure when verifying a named-pipe server process.
#[derive(Debug)]
pub enum ServerTrustError {
    ForeignUser,
    WrongImage(String),
    Win32(windows::core::Error),
}

impl std::fmt::Display for ServerTrustError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerTrustError::ForeignUser => {
                write!(f, "the IPC pipe is served by a different user")
            }
            ServerTrustError::WrongImage(image) => {
                write!(
                    f,
                    "the IPC pipe is not served by LeanGet (process image: {image})"
                )
            }
            ServerTrustError::Win32(err) => write!(f, "cannot verify the IPC pipe server: {err}"),
        }
    }
}

impl std::error::Error for ServerTrustError {}

pub struct OwnedProcessHandle(pub HANDLE);

impl Drop for OwnedProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was opened by `OpenProcess` and is owned by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct OwnedTokenHandle(pub HANDLE);

// SAFETY: A Windows token `HANDLE` is a kernel object handle that can be transferred between
// threads when ownership is moved exclusively; this wrapper only closes it once on drop.
unsafe impl Send for OwnedTokenHandle {}

impl Drop for OwnedTokenHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was opened by `OpenProcessToken` and is owned by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Reads a SID-bearing token information class (e.g. `TokenUser`, `TokenOwner`) into a
/// buffer sized from the API's own length query.
fn token_info_buffer(
    token: HANDLE,
    class: TOKEN_INFORMATION_CLASS,
    min_size: usize,
) -> Result<Vec<u8>, windows::core::Error> {
    // SAFETY: the buffer is sized from the API's own length query and written only by
    // `GetTokenInformation`, which reports the bytes used back through `needed`.
    unsafe {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, class, None, 0, &mut needed);
        if needed == 0 {
            return Err(windows::core::Error::from_win32());
        }
        let mut buffer = vec![0u8; needed as usize];
        GetTokenInformation(
            token,
            class,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )?;
        if (needed as usize) < min_size {
            // The call succeeded, so there is no fresh last-error to report;
            // name the actual problem instead of a possibly-stale code.
            SetLastError(ERROR_INSUFFICIENT_BUFFER);
            return Err(windows::core::Error::from_win32());
        }
        Ok(buffer)
    }
}

/// Copies a SID the OS handed out inside a token-information buffer into a string.
fn sid_to_string(sid: PSID) -> Result<String, windows::core::Error> {
    // SAFETY: `sid` points into a live token-information buffer; the returned string is
    // freed with `LocalFree` after copying it.
    unsafe {
        let mut sid_string = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut sid_string)?;
        let result = match sid_string.to_string() {
            Ok(text) => Ok(text),
            Err(_) => {
                // PWSTR conversion is not a Win32 call, so `from_win32()` could carry a
                // stale ERROR_SUCCESS; pin a deterministic code like `token_info_buffer`.
                SetLastError(ERROR_INVALID_DATA);
                Err(windows::core::Error::from_win32())
            }
        };
        let _ = LocalFree(Some(HLOCAL(sid_string.0.cast())));
        result
    }
}

/// Returns a token's user SID as a string. The buffer and its OS allocation are owned by
/// this function; only the copied string escapes.
pub fn token_user_sid_string(token: HANDLE) -> Result<String, windows::core::Error> {
    let buffer = token_info_buffer(token, TokenUser, std::mem::size_of::<TOKEN_USER>())?;
    // SAFETY: `token_info_buffer` returned at least `size_of::<TOKEN_USER>()` valid bytes.
    let user = unsafe { buffer.as_ptr().cast::<TOKEN_USER>().read_unaligned() };
    sid_to_string(user.User.Sid)
}

/// Returns a token's owner SID as a string. Windows stamps a newly created file (no
/// explicit owner in its security descriptor) with this SID: the user for a normal token,
/// the Administrators group for an elevated admin token.
// Shared with the host build, which includes this file but never checks file owners.
#[allow(dead_code)]
pub fn token_owner_sid_string(token: HANDLE) -> Result<String, windows::core::Error> {
    let buffer = token_info_buffer(token, TokenOwner, std::mem::size_of::<TOKEN_OWNER>())?;
    // SAFETY: `token_info_buffer` returned at least `size_of::<TOKEN_OWNER>()` valid bytes.
    let owner = unsafe { buffer.as_ptr().cast::<TOKEN_OWNER>().read_unaligned() };
    sid_to_string(owner.Owner)
}

/// Returns the current process token's owner SID in string form (`S-1-5-...`).
// Shared with the host build, which includes this file but never checks file owners.
#[allow(dead_code)]
pub fn current_token_owner_sid_string() -> Result<String, windows::core::Error> {
    // SAFETY: the token handle is owned by `OwnedTokenHandle`.
    unsafe {
        let mut raw_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token)?;
        let token = OwnedTokenHandle(raw_token);
        token_owner_sid_string(token.0)
    }
}

/// Returns the current process user's SID in string form (`S-1-5-...`).
pub fn current_user_sid_string() -> Result<String, windows::core::Error> {
    // SAFETY: the token handle is owned by `OwnedTokenHandle`.
    unsafe {
        let mut raw_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token)?;
        let token = OwnedTokenHandle(raw_token);
        token_user_sid_string(token.0)
    }
}

/// The full executable image path of `process`, via `QueryFullProcessImageNameW` on a
/// limited-information handle.
pub fn process_image_path(process: HANDLE) -> Result<String, windows::core::Error> {
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::System::Threading::{PROCESS_NAME_FORMAT, QueryFullProcessImageNameW};

    let mut buffer = vec![0u16; 1024];
    loop {
        let mut len = buffer.len() as u32;
        // SAFETY: the buffer outlives the call; `len` is in/out (capacity, then written length).
        match unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )
        } {
            Ok(()) => {
                return buffer
                    .get(..len as usize)
                    .map(String::from_utf16_lossy)
                    .ok_or_else(windows::core::Error::from_win32);
            }
            Err(err) => {
                // Too-long image path: grow (bounded) and retry instead of failing identity.
                if (len as usize) >= buffer.len()
                    && err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult()
                    && buffer.len() < 32768
                {
                    buffer.resize(((len as usize) + 1).min(32768), 0);
                } else {
                    return Err(err);
                }
            }
        }
    }
}

/// Rejects a pipe served by another user's process or by an image other than `expected`.
/// The DACL already prevents other users from creating the pipe, but this catches a
/// squatted/redirected discovery target before any payload byte is written.
/// RB-04 accepted residual: the peer is identified by the PID the pipe reports, opened
/// and checked for token SID and exact image path; the tiny PID-reuse window between the
/// query and OpenProcess is accepted (see the trust-model note in src/io/ipc.rs).
pub fn verify_named_pipe_server(
    pipe: &std::fs::File,
    expected: &Path,
) -> Result<(), ServerTrustError> {
    use std::os::windows::io::AsRawHandle;

    // SAFETY: `pipe` owns a connected pipe handle; every opened HANDLE is closed by a guard.
    unsafe {
        let mut server_pid = 0u32;
        GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle() as *mut _), &mut server_pid)
            .map_err(ServerTrustError::Win32)?;
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, server_pid)
            .map_err(ServerTrustError::Win32)?;
        let process = OwnedProcessHandle(process);

        let mut raw_token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut raw_token)
            .map_err(ServerTrustError::Win32)?;
        let token = OwnedTokenHandle(raw_token);

        let server_sid = token_user_sid_string(token.0).map_err(ServerTrustError::Win32)?;
        let own_sid = current_user_sid_string().map_err(ServerTrustError::Win32)?;
        if server_sid != own_sid {
            return Err(ServerTrustError::ForeignUser);
        }
        let image = process_image_path(process.0).map_err(ServerTrustError::Win32)?;
        if pipe_server_image_is_leanget(&image, expected) {
            Ok(())
        } else {
            Err(ServerTrustError::WrongImage(image))
        }
    }
}

/// True when `owner` names this process's identity (user SID or token owner SID, so
/// elevated admin tokens whose new files are owned by `BUILTIN\Administrators` match too).
#[allow(dead_code)]
pub fn owner_matches_current_token(
    owner: &str,
    user_sid: Option<&str>,
    token_owner_sid: Option<&str>,
) -> bool {
    [user_sid, token_owner_sid]
        .into_iter()
        .flatten()
        .any(|sid| owner.eq_ignore_ascii_case(sid))
}

/// Verifies an already-open discovery file handle (not a reparse point, owner SID matches
/// the current process token) and reads at most `cap` bytes from it (LG-004).
#[allow(dead_code)]
pub fn read_discovery_handle_safe(file: &mut std::fs::File, cap: usize) -> Option<String> {
    use std::io::Read as _;
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let handle = HANDLE(file.as_raw_handle());

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is a valid open file handle owned by `file`; `info` is a valid out-param.
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }

    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `handle` is live for the call; `GetSecurityInfo` allocates `descriptor` with
    // LocalAlloc and returns `owner` pointing inside it, freed unconditionally below.
    let code = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        )
    };
    let owner_sid = if code == ERROR_SUCCESS {
        sid_to_string(owner).ok()
    } else {
        None
    };
    if !descriptor.is_invalid() {
        // SAFETY: `descriptor` was allocated by `GetSecurityInfo`.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
    }
    let user_sid = current_user_sid_string().ok();
    let token_owner_sid = current_token_owner_sid_string().ok();
    if !owner_sid.is_some_and(|o| {
        owner_matches_current_token(&o, user_sid.as_deref(), token_owner_sid.as_deref())
    }) {
        return None;
    }

    let mut buf = Vec::new();
    file.take((cap as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > cap {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Reads a local IPC discovery file safely (LG-004): opens with
/// `FILE_FLAG_OPEN_REPARSE_POINT`, refuses any reparse point (symlink/junction),
/// verifies the open handle's owner SID against the current process token via
/// `GetSecurityInfo` (no path TOCTOU), and enforces `cap` bytes before UTF-8 decode.
#[allow(dead_code)]
pub fn read_discovery_file_safe(path: &Path, cap: usize) -> Option<String> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    read_discovery_handle_safe(&mut file, cap)
}

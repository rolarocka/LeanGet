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

/// Parsed discovery-file content (LG-R17-002, discovery format v2).
///
/// Format: line 1 is the pipe name (unchanged since v1, so a v1 reader that
/// takes the first line still finds it); optional appended lines
/// `pid=<owner pid>` and `start=<owner process start, Windows FILETIME>`
/// follow. A v1 file (pipe name only) parses with both owner fields `None`
/// and keeps the legacy pipe-liveness stale judgment. Unknown appended
/// lines are ignored (forward compatibility); a malformed `pid=`/`start=`
/// value leaves that field `None` instead of rejecting the whole claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryClaim {
    pub pipe_name: String,
    pub owner_pid: Option<u32>,
    pub owner_start_filetime: Option<u64>,
}

/// Parses discovery-file content into a [`DiscoveryClaim`]. Deliberately
/// lenient about the pipe-name shape (first line, trimmed, non-empty):
/// `published_pipe_name` additionally requires [`valid_pipe_name`], while
/// the stale checks compare against the expected name anyway and must not
/// change behavior for names they already handled. `None` only when there
/// is no first line at all.
pub fn parse_discovery_content(raw: &str) -> Option<DiscoveryClaim> {
    let mut lines = raw.lines();
    let pipe_name = lines.next()?.trim();
    if pipe_name.is_empty() {
        return None;
    }
    let mut claim = DiscoveryClaim {
        pipe_name: pipe_name.to_string(),
        owner_pid: None,
        owner_start_filetime: None,
    };
    for line in lines {
        let line = line.trim();
        if claim.owner_pid.is_none()
            && let Some(value) = line.strip_prefix("pid=")
        {
            claim.owner_pid = value.trim().parse::<u32>().ok().filter(|pid| *pid > 0);
        } else if claim.owner_start_filetime.is_none()
            && let Some(value) = line.strip_prefix("start=")
        {
            claim.owner_start_filetime =
                value.trim().parse::<u64>().ok().filter(|start| *start > 0);
        }
    }
    Some(claim)
}

/// Formats discovery-file content (LG-R17-002): the pipe name on line 1,
/// then `pid=`/`start=` for whichever owner facts are known. No trailing
/// newline is added beyond the separators, matching the v1 single-line
/// shape when both owner fields are absent.
#[allow(dead_code)] // host build includes this file but never publishes a claim
pub fn format_discovery_content(
    pipe_name: &str,
    owner_pid: Option<u32>,
    owner_start_filetime: Option<u64>,
) -> String {
    let mut content = pipe_name.to_string();
    if let Some(pid) = owner_pid.filter(|pid| *pid > 0) {
        content.push_str(&format!("\npid={pid}"));
    }
    if let Some(start) = owner_start_filetime.filter(|start| *start > 0) {
        content.push_str(&format!("\nstart={start}"));
    }
    content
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

pub(crate) struct OwnedProcessHandle(HANDLE);

impl OwnedProcessHandle {
    /// Takes ownership of a process handle returned by a successful Win32 open call.
    ///
    /// # Safety
    /// `handle` must be a live, uniquely owned process HANDLE that may be closed.
    pub(crate) unsafe fn from_raw(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub(crate) fn as_handle(&self) -> HANDLE {
        self.0
    }
}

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

pub(crate) struct OwnedTokenHandle(HANDLE);

impl OwnedTokenHandle {
    /// Takes ownership of a token handle returned by a successful Win32 open call.
    ///
    /// # Safety
    /// `handle` must be a live, uniquely owned token HANDLE that may be closed.
    pub(crate) unsafe fn from_raw(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub(crate) fn as_handle(&self) -> HANDLE {
        self.0
    }
}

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
) -> Result<Vec<usize>, windows::core::Error> {
    // SAFETY: the buffer is sized from the API's own length query and written only by
    // `GetTokenInformation`, which reports the bytes used back through `returned`.
    unsafe {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, class, None, 0, &mut needed);
        if needed == 0 {
            return Err(windows::core::Error::from_win32());
        }

        // WHY: token information embeds native pointers and a SID. Vec<u8> only
        // guarantees byte alignment; use pointer-aligned storage for the returned
        // structures and for the SID pointer passed to Windows APIs below.
        let word_count = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let storage_bytes = word_count
            .checked_mul(std::mem::size_of::<usize>())
            .ok_or_else(windows::core::Error::from_win32)?;
        let mut buffer = vec![0usize; word_count];
        let mut returned = needed;
        GetTokenInformation(
            token,
            class,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &mut returned,
        )?;
        let returned = returned as usize;
        if returned < min_size || returned > storage_bytes {
            // The call succeeded, so there is no fresh last-error to report;
            // name the actual problem instead of a possibly-stale code.
            SetLastError(ERROR_INSUFFICIENT_BUFFER);
            return Err(windows::core::Error::from_win32());
        }
        Ok(buffer)
    }
}

/// Copies an OS-owned SID from a live token-information buffer or security descriptor.
fn sid_to_string(sid: PSID) -> Result<String, windows::core::Error> {
    // ConvertSidToStringSidW requires a valid SID pointer. A security descriptor may
    // legitimately have no owner SID, so reject null before crossing the FFI boundary.
    if sid.0.is_null() {
        return Err(windows::core::Error::from_hresult(
            ERROR_INVALID_DATA.to_hresult(),
        ));
    }
    // SAFETY: `sid` points into a live OS-owned token-information buffer or security
    // descriptor; the returned string is freed with `LocalFree` after copying it.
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
        let token = OwnedTokenHandle::from_raw(raw_token);
        token_owner_sid_string(token.as_handle())
    }
}

/// Returns the current process user's SID in string form (`S-1-5-...`).
pub fn current_user_sid_string() -> Result<String, windows::core::Error> {
    // SAFETY: the token handle is owned by `OwnedTokenHandle`.
    unsafe {
        let mut raw_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token)?;
        let token = OwnedTokenHandle::from_raw(raw_token);
        token_user_sid_string(token.as_handle())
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

/// Creation FILETIME (100 ns ticks since 1601) of the process behind
/// `process`, via `GetProcessTimes`. `None` on any Win32 failure.
#[allow(dead_code)] // host build includes this file but never checks owner liveness
pub fn process_start_filetime(process: HANDLE) -> Option<u64> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetProcessTimes;

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `process` is a valid process handle per this function's contract;
    // all four out-parameters are valid stack FILETIMEs.
    unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) }.ok()?;
    Some(((creation.dwHighDateTime as u64) << 32) | u64::from(creation.dwLowDateTime))
}

/// Creation FILETIME of the current process (`None` on Win32 failure).
#[allow(dead_code)] // host build includes this file but never publishes a claim
pub fn current_process_start_filetime() -> Option<u64> {
    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle for this process.
    process_start_filetime(unsafe { GetCurrentProcess() })
}

/// `true` only when the owner behind `pid` is definitively dead (LG-R17-002):
/// the PID no longer exists (`OpenProcess` -> `ERROR_INVALID_PARAMETER`), the
/// process exited (`GetExitCodeProcess` != `STILL_ACTIVE`), or — when
/// `expected_start` is known — the live process at that PID started at a
/// different time (the PID was reused by an unrelated process). Any other
/// outcome (access denied on a protected process, a failed query) proves
/// nothing and counts as alive, so a live owner is never declared stale on
/// a transient error. A claim without a PID is never proven dead here; its
/// caller falls back to the legacy pipe-liveness judgment.
#[allow(dead_code)] // host build includes this file but never judges claims stale
pub fn owner_pid_is_dead(pid: u32, expected_start: Option<u64>) -> bool {
    use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows::Win32::System::Threading::GetExitCodeProcess;

    if pid == 0 {
        return true;
    }
    // SAFETY: every opened HANDLE is closed by the guard; the pid is a plain number.
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Err(err) => err.code() == ERROR_INVALID_PARAMETER.to_hresult(),
            Ok(handle) => {
                let process = OwnedProcessHandle::from_raw(handle);
                if let Some(expected) = expected_start.filter(|start| *start > 0)
                    && let Some(actual) = process_start_filetime(process.as_handle())
                {
                    // PID reuse: whoever lives at this PID now is not the claim's owner.
                    return actual != expected;
                }
                let mut exit_code = 0u32;
                match GetExitCodeProcess(process.as_handle(), &mut exit_code) {
                    // 259 = STILL_ACTIVE.
                    Ok(()) => exit_code != 259,
                    Err(_) => false,
                }
            }
        }
    }
}

/// Definitive-death verdict for a parsed discovery claim (LG-R17-002);
/// `false` for legacy claims without a PID (see [`owner_pid_is_dead`]).
#[allow(dead_code)] // host build includes this file but never judges claims stale
pub fn discovery_owner_is_dead(claim: &DiscoveryClaim) -> bool {
    claim
        .owner_pid
        .is_some_and(|pid| owner_pid_is_dead(pid, claim.owner_start_filetime))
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
        let process = OwnedProcessHandle::from_raw(process);

        let mut raw_token = HANDLE::default();
        OpenProcessToken(process.as_handle(), TOKEN_QUERY, &mut raw_token)
            .map_err(ServerTrustError::Win32)?;
        let token = OwnedTokenHandle::from_raw(raw_token);

        let server_sid =
            token_user_sid_string(token.as_handle()).map_err(ServerTrustError::Win32)?;
        let own_sid = current_user_sid_string().map_err(ServerTrustError::Win32)?;
        if server_sid != own_sid {
            return Err(ServerTrustError::ForeignUser);
        }
        let image = process_image_path(process.as_handle()).map_err(ServerTrustError::Win32)?;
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

/// `BUILTIN\Administrators`: the owner Windows stamps on files an elevated token creates.
const BUILTIN_ADMINISTRATORS_SID: &str = "S-1-5-32-544";
/// `NT AUTHORITY\SYSTEM`, one of the two ACEs the expected discovery DACL grants.
const SYSTEM_SID: &str = "S-1-5-18";

/// Pure DACL decision for a BA-owned discovery file (P2-2/P3-1): the DACL must be
/// protected (no inheritance from the parent directory) and its allow ACEs must be
/// exactly the template set `PipeSecurity::current_user_only` creates — two ACEs, the
/// current user and SYSTEM, each exactly once (P2-2: no Administrators ACE, since
/// that group is shared by every elevated account on the machine). Subsets,
/// duplicates and extra SIDs — including a leftover Administrators ACE from the
/// pre-P2-2 template — are all refused. Deny (and any other non-allow) ACEs never
/// reach this predicate: enumeration refuses them outright, since the template
/// creates none.
fn ba_owned_dacl_is_expected(
    allow_sids: &[String],
    protected: bool,
    user_sid: Option<&str>,
) -> bool {
    if !protected || allow_sids.len() != 2 {
        return false;
    }
    let Some(user_sid) = user_sid.filter(|sid| !sid.is_empty()) else {
        return false;
    };
    let expected = [user_sid, SYSTEM_SID];
    expected.iter().all(|wanted| {
        let mut count = 0usize;
        for sid in allow_sids {
            if sid.eq_ignore_ascii_case(wanted) {
                count += 1;
            }
        }
        count == 1
    })
}

/// Collects the SID of every ACE in `dacl` as a string, failing closed (`None`) on any
/// query error or any ACE that is not a plain allow ACE: the expected template
/// (`PipeSecurity::current_user_only` in `ipc.rs`) creates only allow ACEs, so a deny,
/// audit, callback or object ACE means the DACL is not that template.
///
/// # Safety
/// `dacl` must point at a valid ACL inside a live security descriptor (here the one
/// allocation `GetSecurityInfo` returned) for the duration of the call.
unsafe fn allow_sids_of_dacl(dacl: *const windows::Win32::Security::ACL) -> Option<Vec<String>> {
    use windows::Win32::Foundation::GENERIC_ALL;
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, GetAce,
        GetAclInformation,
    };
    use windows::Win32::Storage::FileSystem::FILE_ALL_ACCESS;

    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: `dacl` is valid per this function's contract; `info` is a correctly sized
    // out-parameter for `AclSizeInformation`.
    unsafe {
        GetAclInformation(
            dacl,
            (&raw mut info).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .ok()?;

    // ACLs and ACEs are DWORD-aligned; also validate the ACL header's total
    // size before trusting AclBytesInUse as a bound for any ACE pointer.
    let alignment = std::mem::align_of::<u32>();
    let acl_start = dacl as usize;
    // SAFETY: `dacl` points at the live ACL header by this function's contract.
    let acl_header = unsafe { dacl.read_unaligned() };
    let acl_size = usize::from(acl_header.AclSize);
    let acl_bytes_in_use = info.AclBytesInUse as usize;
    if !acl_start.is_multiple_of(alignment)
        || acl_size < std::mem::size_of::<ACL>()
        || acl_bytes_in_use < std::mem::size_of::<ACL>()
        || acl_bytes_in_use > acl_size
    {
        return None;
    }
    let mut sids = Vec::new();
    for index in 0..info.AceCount {
        let mut ace_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `index` is below the ACE count `GetAclInformation` just reported for
        // this same ACL.
        unsafe { GetAce(dacl, index, &mut ace_ptr) }.ok()?;
        if ace_ptr.is_null() {
            return None;
        }
        let ace_address = ace_ptr as usize;
        let ace_offset = ace_address.checked_sub(acl_start)?;
        let remaining = acl_bytes_in_use.checked_sub(ace_offset)?;
        if !ace_address.is_multiple_of(alignment)
            || ace_offset < std::mem::size_of::<ACL>()
            || remaining < std::mem::size_of::<ACE_HEADER>()
        {
            return None;
        }
        // SAFETY: `GetAce` returned an ACE within the live DACL, and the reported
        // ACL byte count proves at least an `ACE_HEADER` remains at this offset.
        let header = unsafe { (ace_ptr as *const ACE_HEADER).read_unaligned() };
        if header.AceType != 0 {
            // Not ACCESS_ALLOWED_ACE_TYPE: deny/audit/callback/object ACE — not the
            // expected template, fail closed.
            return None;
        }
        // Bound the claimed ACE against the actual bytes-in-use reported for this ACL,
        // not only against the SID length claimed inside the ACE. This matters for
        // malformed descriptors whose AceSize extends beyond the containing ACL.
        let ace_size = usize::from(header.AceSize);
        if ace_size < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
            || ace_size > remaining
            || !ace_size.is_multiple_of(alignment)
        {
            return None;
        }
        // SAFETY: the ACE's fixed fields are within the validated ACL range. Read
        // unaligned defensively; the SID itself is addressed in the original ACL below.
        let ace = unsafe { (ace_ptr as *const ACCESS_ALLOWED_ACE).read_unaligned() };
        // Only a full-control ACE can be a template ACE. `PipeSecurity` grants
        // `GA` via SDDL, but the object maps that to `FILE_ALL_ACCESS`
        // (0x001F01FF, which lacks the `GENERIC_ALL` bit) in the stored ACE —
        // cf. the live-pipe DACL assertions in `ipc/tests.rs`. Accept either
        // full form (superset choice): fully-present `FILE_ALL_ACCESS` (the
        // real mapped template) or fully-present `GENERIC_ALL` (unmapped).
        // A read-only or otherwise narrower mask is not the template.
        if ace.Mask & FILE_ALL_ACCESS.0 != FILE_ALL_ACCESS.0
            && ace.Mask & GENERIC_ALL.0 != GENERIC_ALL.0
        {
            return None;
        }
        let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        // SAFETY: `ace_size >= size_of::<ACCESS_ALLOWED_ACE>()` (12 bytes) and
        // `sid_offset == 8`, so `sid_ptr` and `sid_ptr.add(1)` (`SubAuthorityCount`)
        // both lie strictly inside the validated ACE and ACL bounds.
        let sid_ptr = unsafe { (ace_ptr as *const u8).add(sid_offset) };
        // SAFETY: `sid_offset + 1 < ace_size <= remaining` (proven above).
        let sub_authority_count = unsafe { sid_ptr.add(1).read() } as usize;
        let sid_len = 8usize.checked_add(sub_authority_count.checked_mul(4)?)?;
        if sid_offset.checked_add(sid_len)? > ace_size {
            return None;
        }
        // ACL ACEs begin on DWORD boundaries, and SidStart is at offset 8, so
        // the SID pointer remains correctly aligned for ConvertSidToStringSidW.
        let sid = PSID(sid_ptr.cast_mut().cast());
        sids.push(sid_to_string(sid).ok()?);
    }
    Some(sids)
}

/// Verifies an already-open discovery file handle (not a reparse point, owner SID matches
/// the current process token) and reads at most `cap` bytes from it (LG-004). A discovery
/// file owned by `BUILTIN\Administrators` (what an elevated writer's token stamps) is
/// accepted only under the protected expected DACL — see the BA-owned branch below
/// (P2-2/P3-1).
#[allow(dead_code)]
pub fn read_discovery_handle_safe(file: &mut std::fs::File, cap: usize) -> Option<String> {
    use std::io::Read as _;
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    };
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
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `handle` is live for the call; `GetSecurityInfo` allocates `descriptor` with
    // LocalAlloc and returns `owner`/`dacl` pointing inside it, freed exactly once below.
    // OWNER and DACL are requested in one call so the BA-owned branch judges one
    // descriptor snapshot, not two separate queries.
    let code = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
    };
    struct DescriptorGuard(PSECURITY_DESCRIPTOR);
    impl Drop for DescriptorGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was allocated by `GetSecurityInfo` and is owned uniquely
                // by this guard, so it is freed exactly once (including on unwind).
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0.0)));
                }
            }
        }
    }
    let _descriptor_guard = DescriptorGuard(descriptor);
    // Everything the decision needs is copied out of the descriptor before the guard drops.
    let mut owner_sid = None;
    let mut dacl_protected = false;
    let mut allow_sids = None;
    if code == ERROR_SUCCESS && !descriptor.is_invalid() {
        // SAFETY: `descriptor` was allocated by the successful `GetSecurityInfo` above and
        // stays live until `_descriptor_guard` drops; `owner` and `dacl` point inside it.
        // The DACL is enumerated while the descriptor is still live.
        unsafe {
            let mut control_raw: u16 = 0;
            let mut revision = 0u32;
            // The control-word query takes plain out-parameters on the live descriptor.
            let queried = GetSecurityDescriptorControl(descriptor, &mut control_raw, &mut revision);
            dacl_protected = queried.is_ok() && control_raw & SE_DACL_PROTECTED.0 != 0;
            allow_sids = if dacl.is_null() {
                None
            } else {
                // `dacl` points inside the live `descriptor` (see above).
                allow_sids_of_dacl(dacl)
            };
            owner_sid = sid_to_string(owner).ok();
        }
    }
    drop(_descriptor_guard);
    let user_sid = current_user_sid_string().ok();
    let token_owner_sid = current_token_owner_sid_string().ok();
    let owner_sid = owner_sid?;
    if owner_sid.eq_ignore_ascii_case(BUILTIN_ADMINISTRATORS_SID) {
        // BA-owned (P2-2/P3-1): `BUILTIN\Administrators` is shared by every elevated
        // account on the machine, so as an owner it identifies no user — another elevated
        // process's file would pass an owner-only check, while a non-elevated reader
        // (e.g. the browser-launched `leanget_host`) of an elevated app's file would fail
        // it. Per-user separation is restored by the DACL instead: accepted only when the
        // DACL is protected and carries exactly the two allow ACEs
        // `PipeSecurity::current_user_only` creates (current user, SYSTEM, each
        // exactly once — the predicate rejects subsets, duplicates, extra SIDs and
        // any leftover Administrators ACE from the pre-P2-2 template),
        // which also admits that non-elevated reader because the DACL grants its user
        // explicitly. Any DACL query failure refuses
        // (fail closed) — including a null DACL, which Windows would otherwise read as
        // granting everyone.
        let accepted = allow_sids.as_deref().is_some_and(|sids| {
            ba_owned_dacl_is_expected(sids, dacl_protected, user_sid.as_deref())
        });
        if !accepted {
            return None;
        }
    } else if !owner_matches_current_token(
        &owner_sid,
        user_sid.as_deref(),
        token_owner_sid.as_deref(),
    ) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_to_string_rejects_a_null_pointer_before_ffi() {
        assert!(sid_to_string(PSID::default()).is_err());
    }

    const USER: &str = "S-1-5-21-1-2-3-1001";
    const OTHER_USER: &str = "S-1-5-21-9-9-9-1001";

    fn sids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn ba_owned_dacl_accepts_the_exact_template_set() {
        let allow = sids(&[USER, SYSTEM_SID]);
        assert!(ba_owned_dacl_is_expected(&allow, true, Some(USER)));
    }

    #[test]
    fn ba_owned_dacl_rejects_an_extra_allow_sid() {
        let allow = sids(&[USER, SYSTEM_SID, OTHER_USER]);
        assert!(!ba_owned_dacl_is_expected(&allow, true, Some(USER)));
        // Another user's template DACL must not pass for this user either.
        let foreign = sids(&[OTHER_USER, SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(&foreign, true, Some(USER)));
    }

    #[test]
    fn ba_owned_dacl_rejects_subsets_of_the_template_set() {
        // A subset is not the template: the file must carry both ACEs, exactly as
        // `PipeSecurity::current_user_only` creates them.
        let user_only = sids(&[USER]);
        assert!(!ba_owned_dacl_is_expected(&user_only, true, Some(USER)));
        let system_only = sids(&[SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(&system_only, true, Some(USER)));
        assert!(!ba_owned_dacl_is_expected(&[], true, Some(USER)));
        let user_and_system = sids(&[USER, SYSTEM_SID]);
        assert!(ba_owned_dacl_is_expected(
            &user_and_system,
            true,
            Some(USER)
        ));
    }

    #[test]
    fn ba_owned_dacl_rejects_duplicate_sids() {
        let dup_user = sids(&[USER, USER, SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(&dup_user, true, Some(USER)));
        let dup_system = sids(&[USER, SYSTEM_SID, SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(&dup_system, true, Some(USER)));
        // Length two with a duplicate still misses a template SID.
        let dup_user_only = sids(&[USER, USER]);
        assert!(!ba_owned_dacl_is_expected(&dup_user_only, true, Some(USER)));
        let dup_admins = sids(&[
            USER,
            SYSTEM_SID,
            BUILTIN_ADMINISTRATORS_SID,
            BUILTIN_ADMINISTRATORS_SID,
        ]);
        assert!(!ba_owned_dacl_is_expected(&dup_admins, true, Some(USER)));
        // Length three with a duplicate still misses a template SID.
        let dup_user_short = sids(&[USER, USER, SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(
            &dup_user_short,
            true,
            Some(USER)
        ));
    }

    #[test]
    fn ba_owned_dacl_rejects_an_administrators_ace() {
        // P2-2: the pre-P2-2 three-ACE template (with Administrators) is refused.
        let allow = sids(&[USER, SYSTEM_SID, BUILTIN_ADMINISTRATORS_SID]);
        assert!(!ba_owned_dacl_is_expected(&allow, true, Some(USER)));
        // Length two with Administrators instead of SYSTEM is not the template.
        let swapped = sids(&[USER, BUILTIN_ADMINISTRATORS_SID]);
        assert!(!ba_owned_dacl_is_expected(&swapped, true, Some(USER)));
    }

    #[test]
    fn ba_owned_dacl_rejects_an_unprotected_dacl() {
        let allow = sids(&[USER, SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(&allow, false, Some(USER)));
    }

    /// Raw SID bytes for a parsed `S-<rev>-<auth>-<sub...>` string.
    fn sid_bytes(sid: &str) -> Vec<u8> {
        let parts: Vec<u32> = sid
            .trim_start_matches("S-")
            .split('-')
            .map(|part| part.parse().expect("SID component"))
            .collect();
        let (revision, authority, subs) = (parts[0], parts[1], &parts[2..]);
        let mut bytes = vec![revision as u8, subs.len() as u8];
        bytes.extend_from_slice(&(authority as u64).to_be_bytes()[2..]);
        for sub in subs {
            bytes.extend_from_slice(&sub.to_le_bytes());
        }
        bytes
    }

    /// Builds a raw ACL (8-byte header + allow ACEs) in a 4-byte-aligned
    /// buffer. Each entry is `(sid, mask, ace_size_override)`; `None` lays the
    /// ACE out at its true size (`8 + sid_len`).
    fn crafted_dacl(aces: &[(&str, u32, Option<u16>)]) -> Vec<u32> {
        let mut bytes: Vec<u8> = Vec::new();
        let mut body: Vec<u8> = Vec::new();
        for (sid, mask, size_override) in aces {
            let sid = sid_bytes(sid);
            let ace_size = size_override.unwrap_or((8 + sid.len()) as u16);
            body.push(0); // AceType: ACCESS_ALLOWED
            body.push(0); // AceFlags
            body.extend_from_slice(&ace_size.to_le_bytes());
            body.extend_from_slice(&mask.to_le_bytes());
            body.extend_from_slice(&sid);
        }
        bytes.push(2); // ACL_REVISION
        bytes.push(0);
        bytes.extend_from_slice(&((8 + body.len()) as u16).to_le_bytes());
        bytes.extend_from_slice(&(aces.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&body);
        let mut words = vec![0u32; bytes.len().div_ceil(4)];
        // SAFETY: `words` holds `bytes.len()` bytes and outlives the copy.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                words.as_mut_ptr().cast::<u8>(),
                bytes.len(),
            );
        }
        words
    }

    #[test]
    fn crafted_dacl_template_aces_are_collected() {
        use windows::Win32::Foundation::GENERIC_ALL;
        use windows::Win32::Storage::FileSystem::FILE_ALL_ACCESS;

        // Real template ACEs: the SDDL `GA` grant mapped to `FILE_ALL_ACCESS`
        // (same mask the live-pipe DACL assertions expect in `ipc/tests.rs`).
        let dacl = crafted_dacl(&[
            (USER, FILE_ALL_ACCESS.0, None),
            (SYSTEM_SID, FILE_ALL_ACCESS.0, None),
        ]);
        // SAFETY: `dacl` is a well-formed ACL allocation for the call duration.
        let collected = unsafe { allow_sids_of_dacl(dacl.as_ptr().cast()) };
        let collected = collected.expect("template DACL must enumerate");
        assert_eq!(collected.len(), 2);
        assert!(collected.iter().any(|sid| sid == USER));
        assert!(collected.iter().any(|sid| sid == SYSTEM_SID));

        // Superset arm: the unmapped `GENERIC_ALL` form is also accepted.
        let dacl = crafted_dacl(&[
            (USER, GENERIC_ALL.0, None),
            (SYSTEM_SID, GENERIC_ALL.0, None),
        ]);
        // SAFETY: `dacl` is a well-formed ACL allocation for the call duration.
        let collected = unsafe { allow_sids_of_dacl(dacl.as_ptr().cast()) };
        let collected = collected.expect("unmapped GENERIC_ALL DACL must enumerate");
        assert_eq!(collected.len(), 2);
    }

    #[test]
    fn crafted_dacl_invalid_ace_sizes_are_refused() {
        use windows::Win32::Security::ACCESS_ALLOWED_ACE;
        use windows::Win32::Storage::FileSystem::FILE_ALL_ACCESS;

        // AceSize below the fixed allow-ACE part: refused before any SID read.
        let short = (std::mem::size_of::<ACCESS_ALLOWED_ACE>() - 1) as u16;
        let dacl = crafted_dacl(&[(USER, FILE_ALL_ACCESS.0, Some(short))]);
        // SAFETY: the buffer is a well-formed ACL header + ACE bytes; only the
        // claimed `AceSize` is short, which the enumeration must reject.
        assert!(unsafe { allow_sids_of_dacl(dacl.as_ptr().cast()) }.is_none());

        // AceSize covers the fixed part but not the SID that follows it.
        let fixed_only = std::mem::size_of::<ACCESS_ALLOWED_ACE>() as u16;
        let dacl = crafted_dacl(&[(USER, FILE_ALL_ACCESS.0, Some(fixed_only))]);
        // SAFETY: as above.
        assert!(unsafe { allow_sids_of_dacl(dacl.as_ptr().cast()) }.is_none());

        // The SID bytes exist in the buffer, but a non-DWORD-sized ACE is invalid.
        let misaligned = (std::mem::size_of::<ACCESS_ALLOWED_ACE>() + 1) as u16;
        let dacl = crafted_dacl(&[(USER, FILE_ALL_ACCESS.0, Some(misaligned))]);
        // SAFETY: the ACL buffer is allocated and aligned; only AceSize violates
        // the Windows DWORD-alignment requirement.
        assert!(unsafe { allow_sids_of_dacl(dacl.as_ptr().cast()) }.is_none());

        // The SID bytes exist in the buffer, but the claimed ACE extends beyond
        // the containing ACL's actual bytes-in-use and must not be trusted.
        let oversized = !3u16; // Largest DWORD-aligned size representable by AceSize.
        let dacl = crafted_dacl(&[(USER, FILE_ALL_ACCESS.0, Some(oversized))]);
        // SAFETY: the ACL buffer is allocated and aligned; the forged AceSize is
        // deliberately larger than the ACL bytes-in-use reported by Windows.
        assert!(unsafe { allow_sids_of_dacl(dacl.as_ptr().cast()) }.is_none());
    }

    #[test]
    fn crafted_dacl_read_only_mask_is_refused() {
        use windows::Win32::Storage::FileSystem::FILE_ALL_ACCESS;

        // GENERIC_READ carries neither the full FILE_ALL_ACCESS bits nor the
        // GENERIC_ALL bit, so it fails the production mask gate.
        const GENERIC_READ_MASK: u32 = 0x8000_0000;
        let dacl = crafted_dacl(&[
            (USER, FILE_ALL_ACCESS.0, None),
            (SYSTEM_SID, GENERIC_READ_MASK, None),
        ]);
        // SAFETY: `dacl` is a well-formed ACL allocation for the call duration.
        assert!(unsafe { allow_sids_of_dacl(dacl.as_ptr().cast()) }.is_none());
    }

    const PIPE: &str = r"\\.\pipe\LeanGet.IPC.0123456789abcdef0123456789abcdef";

    #[test]
    fn discovery_v2_format_roundtrips_pid_and_start() {
        let content = format_discovery_content(PIPE, Some(4212), Some(133_700_000_000_000_000));
        let parsed = parse_discovery_content(&content).expect("v2 content parses");
        assert_eq!(parsed.pipe_name, PIPE);
        assert_eq!(parsed.owner_pid, Some(4212));
        assert_eq!(parsed.owner_start_filetime, Some(133_700_000_000_000_000));
        // The pipe name stays on line 1 (v1 first-line readers keep working).
        assert_eq!(content.lines().next(), Some(PIPE));
    }

    #[test]
    fn discovery_v1_single_line_parses_as_legacy_claim() {
        let parsed = parse_discovery_content(PIPE).expect("v1 content parses");
        assert_eq!(parsed.pipe_name, PIPE);
        assert_eq!(parsed.owner_pid, None);
        assert_eq!(parsed.owner_start_filetime, None);
        // Formatting without owner facts reproduces the exact v1 shape.
        assert_eq!(format_discovery_content(PIPE, None, None), PIPE);
        assert_eq!(format_discovery_content(PIPE, Some(0), Some(0)), PIPE);
    }

    #[test]
    fn discovery_parse_ignores_unknown_lines_and_bad_values() {
        let raw = format!("{PIPE}\npid=notanumber\nstart=12345\nfuture=v9\npid=77");
        let parsed = parse_discovery_content(&raw).expect("content parses");
        assert_eq!(parsed.pipe_name, PIPE);
        // Malformed first pid= leaves the field open for the later valid one.
        assert_eq!(parsed.owner_pid, Some(77));
        assert_eq!(parsed.owner_start_filetime, Some(12345));
    }

    #[test]
    fn discovery_parse_rejects_empty_content() {
        assert!(parse_discovery_content("").is_none());
        assert!(parse_discovery_content("   \n").is_none());
    }

    #[test]
    fn ba_owned_dacl_rejects_a_missing_current_user() {
        let allow = sids(&[SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(&allow, true, Some(USER)));
        let template = sids(&[USER, SYSTEM_SID]);
        assert!(!ba_owned_dacl_is_expected(&template, true, None));
        assert!(!ba_owned_dacl_is_expected(&template, true, Some("")));
    }
}

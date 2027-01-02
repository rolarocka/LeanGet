use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to rename {from} -> {to}: {source}")]
    RenameFailed {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn is_transient_windows_lock(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    // ERROR_ACCESS_DENIED (5) or ERROR_SHARING_VIOLATION (32) from Windows Defender / indexers.
    matches!(err.raw_os_error(), Some(5) | Some(32))
}

/// Renames `from` to `to` with a short exponential backoff for transient Windows Defender
/// or file-watcher locks (`ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`).
pub fn rename_with_retry(from: &Path, to: &Path) -> Result<(), FsError> {
    rename_with_retry_unless(from, to, || false)
}

/// Like [`rename_with_retry`], but stops before a retry (and reports the
/// last error) once `aborted` holds — finalization uses this so a gate
/// claimed during the backoff sleeps still prevents publishing.
pub fn rename_with_retry_unless<F: Fn() -> bool>(
    from: &Path,
    to: &Path,
    aborted: F,
) -> Result<(), FsError> {
    const BACKOFF_MS: [u64; 8] = [25, 50, 75, 100, 150, 200, 300, 400];

    if let Some(parent) = to.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| FsError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let mut last_err = None;
    if aborted() {
        return Err(FsError::RenameFailed {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "rename aborted before first attempt",
            ),
        });
    }
    for wait_ms in BACKOFF_MS
        .iter()
        .copied()
        .map(Some)
        .chain(std::iter::once(None))
    {
        // Re-check before every attempt: a gate claimed during the previous
        // backoff sleep must not let this attempt publish anyway.
        if aborted() {
            break;
        }
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if is_transient_windows_lock(&err) => {
                if let Some(delay) = wait_ms {
                    last_err = Some(err);
                    if aborted() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(delay));
                    if aborted() {
                        break;
                    }
                } else {
                    return Err(FsError::RenameFailed {
                        from: from.to_path_buf(),
                        to: to.to_path_buf(),
                        source: err,
                    });
                }
            }
            Err(err) => {
                return Err(FsError::RenameFailed {
                    from: from.to_path_buf(),
                    to: to.to_path_buf(),
                    source: err,
                });
            }
        }
    }

    Err(FsError::RenameFailed {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        source: last_err.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "rename retries exhausted",
            )
        }),
    })
}

enum ReplaceOutcome {
    Replaced,
    /// Target is unchanged (or absent); caller falls back to `rename_with_retry` and removes
    /// `from` if that fails.
    NotReplaced,
    /// `ReplaceFileW` reported 1176/1177: the original target may already be gone or moved, so
    /// caller falls back to `rename_with_retry` and must NOT delete `from` if that fails.
    TargetDisplaced,
}

/// Replaces an existing file at `to` with `from`, preserving the target's ACL, file
/// attributes and alternate data streams. Returns [`ReplaceOutcome::Replaced`] when
/// `ReplaceFileW` succeeded, [`ReplaceOutcome::NotReplaced`] when the target does not exist or
/// remains intact, and [`ReplaceOutcome::TargetDisplaced`] on `1176`/`1177` (MSDN warns the
/// target may already have been removed or renamed when `lpBackupFileName` is NULL).
/// RB-08: a plain `MoveFileEx` replacement installs the temp file's inherited ACL/attributes
/// and drops the target's streams.
fn replace_file_preserving_target(from: &Path, to: &Path) -> ReplaceOutcome {
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
    use windows::core::PCWSTR;

    const BACKOFF_MS: [u64; 8] = [25, 50, 75, 100, 150, 200, 300, 400];
    let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    for wait_ms in BACKOFF_MS
        .iter()
        .copied()
        .map(Some)
        .chain(std::iter::once(None))
    {
        // SAFETY: both path buffers are NUL-terminated UTF-16 and stay alive for the call;
        // no backup file and no merge exclusion/reserved pointers are passed.
        match unsafe {
            ReplaceFileW(
                PCWSTR(to_w.as_ptr()),
                PCWSTR(from_w.as_ptr()),
                PCWSTR::null(),
                REPLACE_FILE_FLAGS(0),
                None,
                None,
            )
        } {
            Ok(()) => return ReplaceOutcome::Replaced,
            Err(err) => {
                // windows-core turns Win32 failures into HRESULT_FROM_WIN32 codes, so unwrap
                // them before classifying the failure (RB-08 retry/fallback behavior).
                let raw = err.code().0 as u32;
                let code = if raw & 0xFFFF_0000 == 0x8007_0000 {
                    raw & 0xFFFF
                } else {
                    raw
                };
                // Target vanished (or never existed): the caller renames into a new path.
                if matches!(code, 2 | 3) {
                    return ReplaceOutcome::NotReplaced;
                }
                // ERROR_UNABLE_TO_MOVE_REPLACEMENT (1176) / _2 (1177) with NULL backup: do not
                // retry ReplaceFileW — the target may already be gone/moved, and `from` must be
                // preserved if the fallback rename fails too.
                if matches!(code, 1176 | 1177) {
                    return ReplaceOutcome::TargetDisplaced;
                }
                // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), or
                // ERROR_UNABLE_TO_REMOVE_REPLACED (1175): both files keep their original names.
                if matches!(code, 5 | 32 | 1175)
                    && let Some(delay) = wait_ms
                {
                    std::thread::sleep(Duration::from_millis(delay));
                    continue;
                }
                return ReplaceOutcome::NotReplaced;
            }
        }
    }
    ReplaceOutcome::NotReplaced
}

/// Temp files older than this are leftovers of a crashed write, never of a live writer.
const STALE_TMP_AGE: Duration = Duration::from_secs(60 * 60);

const MAX_SWEPT_TARGETS: usize = 256;
const MAX_SWEEP_DIR_ENTRIES: usize = 2048;
static SWEPT_TARGETS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

/// `true` when `meta` (from `symlink_metadata`, so the final component itself
/// is described, not its target) is a symlink or any NTFS reparse point.
fn is_reparse_metadata(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Best-effort, once per target (bounded): removes `<file_name>.leanget-tmp.*` siblings that a crashed
/// earlier run left behind. Only files older than [`STALE_TMP_AGE`] are touched.
fn sweep_stale_tmp_files(path: &Path, file_name: &str) {
    let swept = SWEPT_TARGETS.get_or_init(|| Mutex::new(HashSet::new()));
    let Ok(mut swept) = swept.lock() else {
        return;
    };
    if swept.contains(path) {
        return;
    }
    if swept.len() >= MAX_SWEPT_TARGETS {
        swept.clear();
    }
    swept.insert(path.to_path_buf());
    drop(swept);

    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{file_name}.leanget-tmp.");
    let now = SystemTime::now();
    for entry in entries.flatten().take(MAX_SWEEP_DIR_ENTRIES) {
        let entry_name = entry.file_name();
        let entry_name = entry_name.to_string_lossy();
        let Some(suffix) = entry_name.strip_prefix(prefix.as_str()) else {
            continue;
        };
        // RB-07: only LeanGet's own `<name>.leanget-tmp.<pid>.<seq>` files are
        // candidates. Another application's `<name>.tmp.<pid>.<seq>` or
        // `<name>.tmp.<anything>` in the same (possibly shared) folder must
        // never be deleted by LeanGet.
        let mut parts = suffix.split('.');
        let (Some(pid), Some(seq)) = (parts.next(), parts.next()) else {
            continue;
        };
        if parts.next().is_some() || seq.parse::<u64>().is_err() {
            continue;
        }
        let Ok(owner_pid) = pid.parse::<u32>() else {
            continue;
        };
        // Besitz: a tmp file whose owning pid is still alive may belong to a
        // running (second) LeanGet instance mid-write, however old its mtime
        // looks (clock skew, long write). Only a dead owner's leftover is ours
        // to sweep; our own pid is alive by definition.
        if owner_pid == std::process::id() || process_is_alive(owner_pid) {
            continue;
        }
        // P3-1: describe the candidate itself, never its target. A planted
        // symlink/junction under our tmp name must survive the sweep (and be
        // logged) instead of having its age judged by the target's mtime and
        // the name unlinked on that basis.
        let Ok(link_meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_reparse_metadata(&link_meta) {
            crate::io::diag::note(&format!(
                "skipping stale-tmp sweep for reparse candidate {}; keeping it",
                entry.path().display()
            ));
            continue;
        }
        let is_stale = link_meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_TMP_AGE);
        if is_stale {
            // Delete through a handle whose identity was just verified, so a
            // file swapped in after the metadata check is never unlinked.
            if let Some(identity) = path_identity_no_reparse(&entry.path()) {
                delete_path_if_identity(&entry.path(), identity);
            }
        }
    }
}

/// Atomically writes `bytes` to `path` by flushing a unique sibling `.tmp` file and renaming it.
/// Reads at most `cap` bytes of `path` (one extra byte is read to detect
/// overflow). `None` when the file is missing, unreadable, or larger than
/// `cap` — callers treat that exactly like their existing missing/corrupt
/// fallbacks, without ever allocating a whole oversized file first.
pub fn read_capped(path: &Path, cap: usize) -> Option<Vec<u8>> {
    let mut file = open_read_no_reparse(path).ok()?;
    let mut buf = Vec::new();
    (&mut file)
        .take((cap as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > cap {
        return None;
    }
    Some(buf)
}

/// Like [`read_capped`], but distinguishes a missing file (`Ok(None)`) from
/// an unreadable / reparse / oversized one (`Err`), so config loading can
/// tell a first run apart from a transient lock or a planted symlink
/// instead of resetting to defaults for all three.
pub(crate) fn read_capped_checked(path: &Path, cap: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = match open_read_no_reparse(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut buf = Vec::new();
    (&mut file)
        .take((cap as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds the size cap",
        ));
    }
    Ok(Some(buf))
}

/// Persisted directory/file identity used by existing state and path checks.
pub(crate) type FileIdentity = (u32, u32, u32);

pub(crate) fn handle_identity(file: &File) -> Option<FileIdentity> {
    use std::os::windows::io::AsRawHandle;
    file_id_of(windows::Win32::Foundation::HANDLE(file.as_raw_handle())).ok()
}

/// Stronger short-lived identity for file publication and cleanup.
/// Creation time distinguishes a replacement when the filesystem reuses a file ID.
pub(crate) type FileObjectIdentity = crate::io::win32_file::FileObjectIdentity;

pub(crate) fn handle_object_identity(file: &File) -> Option<FileObjectIdentity> {
    crate::io::win32_file::file_object_identity_of(file).ok()
}

pub(crate) fn path_object_identity_no_reparse(path: &Path) -> Option<FileObjectIdentity> {
    let file = open_read_no_reparse(path).ok()?;
    handle_object_identity(&file)
}

pub(crate) fn delete_path_if_object_identity(path: &Path, identity: FileObjectIdentity) -> bool {
    let Ok(file) = open_delete_no_reparse(path) else {
        return false;
    };
    if handle_object_identity(&file) != Some(identity) {
        return false;
    }
    delete_file_via_handle(&file)
}

/// Identity of the file OR directory at `path`, opened without following a
/// symlink/junction (cloud placeholders identity-verified like
/// [`open_read_no_reparse`]). `None` when missing, a link, or unreadable.
pub(crate) fn path_identity_no_reparse(path: &Path) -> Option<FileIdentity> {
    if let Ok(file) = open_read_no_reparse(path) {
        return handle_identity(&file);
    }
    // Directory: needs FILE_FLAG_BACKUP_SEMANTICS to open at all.
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    // A reparse directory (junction/symlink) opened this way binds the link
    // itself; refuse it so callers never treat a link as the owned folder.
    // Cloud-filter folders keep their identity (same rule as files).
    let attrs = handle_file_attributes(&dir).ok()?;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        use std::os::windows::io::AsRawHandle;
        let tag = reparse_tag_of(windows::Win32::Foundation::HANDLE(dir.as_raw_handle())).ok()?;
        if !is_cloud_reparse_tag(tag) {
            return None;
        }
    }
    handle_identity(&dir)
}

/// Deletes `path` only when it still is the file object `identity` names:
/// opens without following links, re-verifies the identity on the handle,
/// and marks deletion through that handle. A swapped-in foreign file (or a
/// link) is left untouched. Returns whether the delete was issued.
pub(crate) fn delete_path_if_identity(path: &Path, identity: FileIdentity) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let mut opts = OpenOptions::new();
    opts.access_mode(DELETE.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let Ok(file) = opts.open(path) else {
        return false;
    };
    if handle_identity(&file) != Some(identity) {
        return false;
    }
    delete_file_via_handle(&file)
}

/// `true` when a process with `pid` exists (access-denied counts as alive:
/// only a definitive not-found proves the owner is gone).
fn process_is_alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: OpenProcess with a pid and no handle inheritance; the returned
    // handle is closed immediately. A null result is reported as an error.
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => {
            // SAFETY: `handle` was just returned by OpenProcess and is owned here.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
            true
        }
        Err(err) => {
            // ERROR_INVALID_PARAMETER (87) is the documented not-found answer.
            err.code().0 as u32 & 0xFFFF != 87
        }
    }
}

/// RB-05: read-only sibling of [`open_no_reparse`]. Opens the final path component with
/// `FILE_FLAG_OPEN_REPARSE_POINT` so a planted symlink/junction on a state, config, manifest
/// or discovery file is refused instead of redirecting the read; cloud placeholders are
/// re-opened only after the handle proves the same file identity (same rule as writes).
fn open_read_no_reparse(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let refuse_link = || {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "path is a symbolic link or junction; refusing to follow it",
        )
    };
    let open = |open_reparse: bool| {
        let mut opts = OpenOptions::new();
        opts.read(true);
        if open_reparse {
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        opts.open(path)
    };

    let file = open(true)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` is a valid open handle owned by this scope for the call; `info` is a
    // valid out-parameter.
    unsafe {
        windows::Win32::Storage::FileSystem::GetFileInformationByHandle(
            windows::Win32::Foundation::HANDLE(file.as_raw_handle()),
            &mut info,
        )
    }
    .map_err(std::io::Error::from)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(file);
    }
    let tag = reparse_tag_of(windows::Win32::Foundation::HANDLE(file.as_raw_handle()))?;
    if tag == IO_REPARSE_TAG_SYMLINK || tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    if !is_cloud_reparse_tag(tag) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "path is an unsupported reparse point; refusing to follow it",
        ));
    }
    let first_id = crate::io::win32_file::file_object_identity_of(&file)?;
    drop(file);
    let reopened = open(false)?;
    let reopened_handle = windows::Win32::Foundation::HANDLE(reopened.as_raw_handle());
    if crate::io::win32_file::file_object_identity_of(&reopened)? != first_id {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "path changed identity while opening; refusing to follow it",
        ));
    }
    let reopened_tag = reparse_tag_of(reopened_handle)?;
    if reopened_tag == IO_REPARSE_TAG_SYMLINK || reopened_tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    Ok(reopened)
}

/// Microsoft cloud-filter reparse tags (`IO_REPARSE_TAG_CLOUD*`,
/// `0x9000_001A`..=`0x9000_F01A`): the varying provider digit sits in bits
/// 12-15, so masking those bits classifies every documented cloud tag.
/// Only these tags may take the identity-verified re-open path in
/// `open_no_reparse`; every other non-link tag stays refused (fail closed).
fn is_cloud_reparse_tag(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A
}

/// `(volume serial, file index high, file index low)` of an open handle:
/// the identity used for persisted directory identity checks.
fn file_id_of(handle: windows::Win32::Foundation::HANDLE) -> std::io::Result<(u32, u32, u32)> {
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is a valid open file handle; `info` is a valid
    // out-parameter for `GetFileInformationByHandle`.
    unsafe { GetFileInformationByHandle(handle, &mut info) }.map_err(std::io::Error::from)?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

/// Reparse tag of an open handle, via `GetFileInformationByHandleEx`.
/// The caller passes a valid open file HANDLE owned for the call duration.
fn reparse_tag_of(handle: windows::Win32::Foundation::HANDLE) -> std::io::Result<u32> {
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_TAG_INFO, FileAttributeTagInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `handle` is a valid open file handle; `info` is a correctly
    // sized out-parameter for `FileAttributeTagInfo`.
    unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileAttributeTagInfo,
            &mut info as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of_val(&info) as u32,
        )
    }
    .map_err(std::io::Error::from)?;
    Ok(info.ReparseTag)
}

/// Opens `path` for writing without ever following a symlink/junction,
/// and verifies the opened handle itself: the decision is made on the
/// handle, not on a path check that a racing planter could swap between
/// check and open (the `.part` TOCTOU).
/// `FILE_FLAG_OPEN_REPARSE_POINT` makes the open bind the reparse point
/// itself. Symlink (`IO_REPARSE_TAG_SYMLINK`) and mount-point
/// (`IO_REPARSE_TAG_MOUNT_POINT`) handles are refused outright. Other
/// reparse tags (e.g. OneDrive cloud placeholders, whose `.part` files
/// would otherwise become unresumable once dehydrated) are re-opened
/// without the flag ONLY when the new handle proves to be the same file
/// object (volume serial, file index, and creation time) and does not itself
/// resolve to a symlink/mount-point tag — the identity check is what keeps the
/// re-open from reopening the symlink-swap window (LG-010 part 2).
/// Callers keep their cheap `symlink_metadata` pre-check as defense in depth.
pub(crate) fn open_no_reparse(path: &Path, read: bool, truncate: bool) -> std::io::Result<File> {
    open_verified_no_reparse(path, read, false, true, truncate)
}

/// RB-11: opens an existing file for the Mark-of-the-Web writer without following
/// symlinks/junctions; never creates or truncates.
fn open_existing_no_reparse(path: &Path) -> std::io::Result<File> {
    open_verified_no_reparse(path, true, false, false, false)
}

/// LG-R18-008: append handle for the diagnostic log, mirroring
/// [`open_no_reparse`] — `FILE_FLAG_OPEN_REPARSE_POINT` plus the same
/// handle-bound symlink/mount-point refusal and identity-verified cloud
/// re-open — but with append access (`FILE_APPEND_DATA`, on top of generic
/// write) instead of write/truncate, so writes always land at end-of-file
/// under the diag locks. Sharing read/write/delete lets a log viewer read
/// the file and lets a peer process rotate it while this handle is open.
pub(crate) fn open_append_no_reparse(path: &Path) -> std::io::Result<File> {
    open_verified_no_reparse(path, false, true, true, false)
}

fn open_verified_no_reparse(
    path: &Path,
    read: bool,
    append: bool,
    create: bool,
    truncate: bool,
) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let refuse_link = || {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "part path is a symbolic link; refusing to follow it",
        )
    };
    let build_opts = |open_reparse: bool, truncate: bool| {
        let mut opts = OpenOptions::new();
        if append {
            use windows::Win32::Storage::FileSystem::{
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            // Generic write plus append access (LG-R18-008); std seeks to
            // end-of-file before each write, so a line appended through this
            // handle cannot land mid-file even if a peer grew the log.
            opts.write(true).append(true);
            opts.share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0);
        } else {
            opts.write(true).truncate(truncate);
        }
        opts.create(create);
        if read {
            opts.read(true);
        }
        if open_reparse {
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        opts
    };

    let file = build_opts(true, truncate).open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` is a valid open handle owned by this scope for the
    // call; `info` is a valid out-parameter.
    unsafe {
        windows::Win32::Storage::FileSystem::GetFileInformationByHandle(
            windows::Win32::Foundation::HANDLE(file.as_raw_handle()),
            &mut info,
        )
    }
    .map_err(std::io::Error::from)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(file);
    }
    let tag = reparse_tag_of(windows::Win32::Foundation::HANDLE(file.as_raw_handle()))?;
    if tag == IO_REPARSE_TAG_SYMLINK || tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    if !is_cloud_reparse_tag(tag) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "part path is an unsupported reparse point; refusing to follow it",
        ));
    }
    // Cloud placeholder tag (e.g. a dehydrated OneDrive `.part`): drop the
    // reparse-bound handle and re-open plainly, then prove the new handle
    // is the same file object before trusting it.
    let first_id = crate::io::win32_file::file_object_identity_of(&file)?;
    drop(file);
    // LG-002: never truncate on the reopen. A same-user symlink swap between
    // the drop above and this open must not zero a victim file before the
    // identity check below rejects it; truncation happens only after both
    // the file-identity and reparse-tag checks pass.
    let reopened = build_opts(false, false).open(path)?;
    let reopened_handle = windows::Win32::Foundation::HANDLE(reopened.as_raw_handle());
    if crate::io::win32_file::file_object_identity_of(&reopened)? != first_id {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "part path changed identity while opening; refusing to follow it",
        ));
    }
    let reopened_tag = reparse_tag_of(reopened_handle)?;
    if reopened_tag == IO_REPARSE_TAG_SYMLINK || reopened_tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    if truncate {
        reopened.set_len(0)?;
    }
    Ok(reopened)
}

/// Marks an open file sparse (`FSCTL_SET_SPARSE`) so growing it with `set_len` does not
/// force NTFS to synchronously zero-fill the valid-data length once a multi-segment download
/// writes near the end (P-03). Best-effort: returns `false` on filesystems that do not
/// support sparse files (FAT32/exFAT) and leaves the file untouched and usable.
pub fn try_enable_sparse(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{FILE_SET_SPARSE_BUFFER, FSCTL_SET_SPARSE};

    let input = FILE_SET_SPARSE_BUFFER { SetSparse: true };
    let mut returned: u32 = 0;
    // SAFETY: `file` is a valid open handle owned by the caller for the duration of the
    // call; `input` and `returned` are valid in/out buffers sized for FSCTL_SET_SPARSE.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_SET_SPARSE,
            Some(&input as *const FILE_SET_SPARSE_BUFFER as *const std::ffi::c_void),
            std::mem::size_of::<FILE_SET_SPARSE_BUFFER>() as u32,
            None,
            0,
            Some(&mut returned as *mut u32),
            None,
        )
    }
    .is_ok()
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    write_atomic_with(path, bytes, |_| Ok(()))
}

/// Like [`write_atomic`], but calls `before_rename` on the fully written temp file before it
/// replaces `path`. Remote-ZIP extraction uses this to attach Mark-of-the-Web to the temp file,
/// so a crash between the rename and a later marking step cannot leave an unmarked file.
pub fn write_atomic_with<F>(path: &Path, bytes: &[u8], before_rename: F) -> Result<(), FsError>
where
    F: FnOnce(&Path) -> Result<(), FsError>,
{
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| FsError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
        // Parent-junction swap: the final parent component must be a real
        // directory, not a symlink/junction planted (or swapped in) to
        // redirect config/state/meta writes elsewhere. Cloud-filter folders
        // (OneDrive) keep working via the identity-verified tag rule; a
        // link parent fails closed instead of writing through it. Higher
        // ancestors are the user's chosen profile/download location and
        // stay trusted, mirroring the extraction trusted-base rule.
        if path_identity_no_reparse(parent).is_none()
            && fs::symlink_metadata(parent).is_ok_and(|meta| is_reparse_metadata(&meta))
        {
            return Err(FsError::Io {
                path: parent.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "parent folder is a symbolic link or junction; refusing to write through it",
                ),
            });
        }
    }

    let mut seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    sweep_stale_tmp_files(path, &file_name);
    // Exclusive-create the temp file: the predictable <pid>.<seq> name must
    // never truncate through a planted symlink. On a taken name, advance the
    // sequence and retry instead of following the link.
    let mut attempt = 0u32;
    let (tmp_path, mut file) = loop {
        let candidate = path.with_file_name(format!("{file_name}.leanget-tmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(created) => break (candidate, created),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 64 => {
                seq = seq.wrapping_add(1);
                attempt += 1;
            }
            Err(source) => {
                return Err(FsError::Io {
                    path: candidate,
                    source,
                });
            }
        }
    };

    let write_result = (|| -> Result<(), FsError> {
        file.write_all(bytes).map_err(|source| FsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.flush().map_err(|source| FsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_data().map_err(|source| FsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        Ok(())
    })();

    // Tmp identity: everything after the exclusive create is path-based
    // (hook, ReplaceFileW, cleanup), so capture the created file object and
    // prove the path still names it before publishing or deleting. A
    // swapped-in foreign file at the tmp name is neither published over
    // the target nor unlinked by our cleanup.
    let Some(tmp_identity) = handle_object_identity(&file) else {
        // Without a stable file identity, neither path-based publication nor cleanup is safe.
        // Leave the uniquely named temp file behind rather than touching a potentially swapped path.
        drop(file);
        return Err(FsError::Io {
            path: tmp_path,
            source: std::io::Error::other(
                "could not verify temp file identity; refusing to publish or clean up by path",
            ),
        });
    };
    let cleanup_tmp = |tmp_path: &Path| {
        delete_path_if_object_identity(tmp_path, tmp_identity);
    };
    if let Err(err) = write_result {
        drop(file);
        cleanup_tmp(&tmp_path);
        return Err(err);
    }

    // Close the handle explicitly before the hook and the rename: on
    // Windows neither the Mark-of-the-Web writer nor the rename must race
    // our own still-open temp-file handle (LG-012).
    drop(file);
    if let Err(err) = before_rename(&tmp_path) {
        cleanup_tmp(&tmp_path);
        return Err(err);
    }
    if path_object_identity_no_reparse(&tmp_path) != Some(tmp_identity) {
        return Err(FsError::Io {
            path: tmp_path.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "temp file changed identity before publish; refusing to publish a swapped file",
            ),
        });
    }
    match replace_file_preserving_target(&tmp_path, path) {
        ReplaceOutcome::Replaced => {}
        ReplaceOutcome::NotReplaced => {
            if let Err(err) = rename_with_retry(&tmp_path, path) {
                cleanup_tmp(&tmp_path);
                return Err(err);
            }
        }
        ReplaceOutcome::TargetDisplaced => {
            // Keep the only surviving copy of the new content on disk if rename fails.
            rename_with_retry(&tmp_path, path)?;
        }
    }

    Ok(())
}

/// NTFS Alternate Data Stream writer for Windows Mark-of-the-Web (`:Zone.Identifier`).
/// Secret/signed query tokens in `host_url` and `referrer` are redacted before writing.
/// Returns `Err` when the stream cannot be created or written (LG-022); callers decide
/// whether that is fatal or a logged best-effort miss (non-NTFS targets cannot carry ADS).
/// Whether `path` looks like an executable/script type for which a missing
/// Mark-of-the-Web must fail closed (SmartScreen is the user's last line).
pub fn is_executable_extension(path: &Path) -> bool {
    // LG-036: a dot-only name (`.exe`) has no `extension()` in Rust, so fall
    // back to the file name's suffix after the leading dot.
    let ext = match path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
    {
        Some(ext) => ext,
        None => {
            let Some(name) = path.file_name().map(|n| n.to_string_lossy()) else {
                return false;
            };
            let Some(suffix) = name.strip_prefix('.') else {
                return false;
            };
            if suffix.contains('.') {
                return false;
            }
            suffix.to_ascii_lowercase()
        }
    };
    {
        matches!(
            ext.as_str(),
            "exe"
                    | "msi"
                    | "msix"
                    | "appx"
                    | "jar"
                    | "inf"
                    | "cpl"
                    | "msc"
                    | "bat"
                    | "cmd"
                    | "ps1"
                    | "psm1"
                    | "psd1"
                    | "scr"
                    | "com"
                    | "pif"
                    | "reg"
                    | "hta"
                    | "js"
                    | "vbs"
                    | "vbe"
                    | "jse"
                    | "wsf"
                    | "wsh"
                    | "lnk"
                    | "dll"
                    | "sys"
                    | "ocx"
                    | "drv"
                    | "iso"
                    | "img"
                    | "vhd"
                    | "vhdx"
                    | "chm"
                    | "url"
                    | "docm"
                    | "xlsm"
                    | "pptm"
                    | "appref-ms"
                    | "diagcab"
                    | "msixbundle"
                    | "appxbundle"
                    | "application"
                    | "xbap"
                    | "gadget"
                    | "scf"
                    | "shb"
                    | "sct"
                    | "wsc"
                    | "dotm"
                    | "xltm"
                    | "potm"
                    | "mde"
                    | "ade"
                    | "xll"
                    // LG-036 additions (2026-12-23 review): update/search
                    // helpers, macro template/add-in formats, Python.
                    | "msu"
                    | "msp"
                    | "rdp"
                    | "jnlp"
                    | "search-ms"
                    | "searchconnector-ms"
                    | "settingcontent-ms"
                    | "library-ms"
                    | "xlam"
                    | "ppam"
                    | "ppsm"
                    | "py"
                    | "pyw"
        )
    }
}

fn zone_identifier_content(referrer: Option<&str>, host_url: Option<&str>) -> String {
    let mut content = String::from("[ZoneTransfer]\r\nZoneId=3\r\n");
    // Zone-origin hygiene: only a clean http/https origin is written. A
    // scheme-less, non-http(s), or authority-malformed value (spaces, quotes,
    // controls, empty host) is dropped entirely instead of landing in the
    // ADS as a misleading ReferrerUrl/HostUrl.
    let clean_origin = |value: &str| -> Option<String> {
        let safe = strip_zone_control_chars(&crate::core::log_redact::redact_log_text(value));
        let safe = safe.split(['?', '#']).next().unwrap_or(&safe);
        let origin = origin_only(safe);
        let (scheme, authority) = origin.split_once("://")?;
        if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
            || authority.is_empty()
            || authority
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>' | '|'))
        {
            return None;
        }
        Some(origin)
    };
    if let Some(origin) = referrer
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(clean_origin)
    {
        content.push_str(&format!("ReferrerUrl={origin}\r\n"));
    }
    if let Some(origin) = host_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(clean_origin)
    {
        content.push_str(&format!("HostUrl={origin}\r\n"));
    }
    content
}

/// Whether the volume holding `path` supports named data streams
/// (`FILE_NAMED_STREAMS`), i.e. can carry a `:Zone.Identifier` ADS at all.
/// `Some(false)` is definitive (FAT32/exFAT and similar): Mark-of-the-Web
/// is impossible there by filesystem design, so callers treat a marking
/// failure as best-effort-with-log instead of failing the download or
/// extraction closed forever. `None` means "unknown" (query failed or
/// non-Windows) and must keep the fail-closed behaviour.
#[cfg(windows)]
pub(crate) fn volume_supports_named_streams(path: &Path) -> Option<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    use windows::core::PCWSTR;

    // FILE_NAMED_STREAMS (Win32_System_SystemServices, not in the enabled
    // feature set): the volume supports named streams.
    const FILE_NAMED_STREAMS: u32 = 0x0004_0000;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut volume_path = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated and outlives the call;
    // `volume_path` is a writable buffer whose length the wrapper passes.
    unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut volume_path) }.ok()?;
    let mut flags: u32 = 0;
    // SAFETY: `volume_path` was filled with a NUL-terminated volume root by
    // the call above; `flags` is a valid out-parameter.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(volume_path.as_ptr()),
            None,
            None,
            None,
            Some(std::ptr::addr_of_mut!(flags)),
            None,
        )
    }
    .ok()?;
    Some(flags & FILE_NAMED_STREAMS != 0)
}

#[cfg(not(windows))]
pub(crate) fn volume_supports_named_streams(_path: &Path) -> Option<bool> {
    None
}

pub fn write_zone_identifier(
    path: &Path,
    referrer: Option<&str>,
    host_url: Option<&str>,
) -> Result<(), String> {
    // RB-11: re-resolving the path here would reopen the TOCTOU window after the earlier
    // handle check. Open the base file without following reparse points and anchor the
    // stream creation to that handle; a path swap then cannot redirect the Mark-of-the-Web.
    let file = open_existing_no_reparse(path).map_err(|err| {
        format!(
            "could not open Mark-of-the-Web target {}: {err}",
            path.display()
        )
    })?;
    write_zone_identifier_for_file(&file, path, referrer, host_url)
}

/// Like [write_zone_identifier], but writes the stream on an already open handle.
/// Archive extraction uses this so a path swap after the exclusive create cannot redirect
/// the Mark-of-the-Web to another file object (RB-11).
pub fn write_zone_identifier_for_file(
    file: &File,
    path: &Path,
    referrer: Option<&str>,
    host_url: Option<&str>,
) -> Result<(), String> {
    let content = zone_identifier_content(referrer, host_url);
    write_zone_stream_via_handle(file, &content, path)
}

/// Creates or truncates the ":Zone.Identifier" stream relative to an open handle via
/// NtCreateFile with RootDirectory, so the stream is bound to the file object the handle
/// refers to rather than a freshly resolved path (RB-11).
fn write_zone_stream_via_handle(base: &File, content: &str, path: &Path) -> Result<(), String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows::Wdk::Storage::FileSystem::{
        FILE_OVERWRITE_IF, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
    };
    use windows::Win32::Foundation::{HANDLE, OBJ_CASE_INSENSITIVE, UNICODE_STRING};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    use windows::Win32::System::IO::IO_STATUS_BLOCK;
    use windows::core::PWSTR;

    let stream_name: Vec<u16> = ":Zone.Identifier".encode_utf16().chain(Some(0)).collect();
    let unicode = UNICODE_STRING {
        Length: ((stream_name.len() - 1) * 2) as u16,
        MaximumLength: (stream_name.len() * 2) as u16,
        Buffer: PWSTR(stream_name.as_ptr() as *mut _),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: HANDLE(base.as_raw_handle()),
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut ads_handle = HANDLE::default();
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: the base handle is a valid open file handle; the relative stream name,
    // UNICODE_STRING and OBJECT_ATTRIBUTES stay alive for the call; the returned handle
    // is owned and transferred into a File below only on success.
    let status = unsafe {
        NtCreateFile(
            &mut ads_handle,
            FILE_GENERIC_WRITE,
            &attrs,
            &mut iosb,
            None,
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OVERWRITE_IF,
            FILE_SYNCHRONOUS_IO_NONALERT,
            None,
            0,
        )
    };
    if status.0 < 0 || ads_handle.is_invalid() {
        return Err(format!(
            "could not create Mark-of-the-Web stream for {}: NTSTATUS 0x{:08X}",
            path.display(),
            status.0 as u32
        ));
    }
    // SAFETY: NtCreateFile succeeded and returned a non-null, non-INVALID_HANDLE_VALUE
    // owned handle to the stream, transferred exclusively into `File`.
    let mut file = unsafe { File::from_raw_handle(ads_handle.0 as _) };
    file.write_all(content.as_bytes()).map_err(|err| {
        format!(
            "could not write Mark-of-the-Web stream for {}: {err}",
            path.display()
        )
    })?;
    Ok(())
}

/// Keeps only `scheme://authority`: URL paths can carry opaque per-download
/// tokens (`/dl/<token>/file`) that redaction (query-focused) would leave in
/// the Mark-of-the-Web. Any userinfo in the authority is replaced by `***`
/// (LG-007/LG-040, defense in depth behind `redact_log_text`), and the
/// authority ends at the first `/` or `\`. Scheme-less values keep only the
/// authority segment.
fn origin_only(value: &str) -> String {
    let (prefix, rest) = match value.find("://") {
        Some(scheme_end) => (Some(&value[..scheme_end + 3]), &value[scheme_end + 3..]),
        None => (None, value),
    };
    let authority_end = rest.find(['/', '\\']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let authority = match authority.rfind('@') {
        Some(at) => format!("***{}", &authority[at..]),
        None => authority.to_string(),
    };
    match prefix {
        Some(prefix) => format!("{prefix}{authority}"),
        None => authority,
    }
}

/// Removes CR/LF/NUL so a crafted referrer/host cannot inject extra `Zone.Identifier` lines.
fn strip_zone_control_chars(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
        .collect()
}

/// LG-015: handle helpers relocated from src/core so production unsafe
/// Win32 code lives under src/io (AGENTS.md section 6).
#[cfg(windows)]
pub(crate) fn delete_file_via_handle(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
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

#[cfg(not(windows))]
pub(crate) fn delete_file_via_handle(file: &File) -> bool {
    let _ = file;
    false
}

/// POSIX-semantics delete through the handle
/// (`FileDispositionInfoEx` + DELETE|POSIX_SEMANTICS, Windows 10 1709+):
/// closing this handle removes the directory entry immediately even
/// while other handles (antivirus/indexer) still hold the file, so the
/// name can be reused at once without a delete-pending window that
/// makes the next rename fail with ERROR_INVALID_NAME or vanish.
/// Returns `false` when unsupported (older Windows, some network/FAT
/// volumes); callers fall back to rename-aside/classic delete.
#[cfg(windows)]
pub(crate) fn delete_file_posix_via_handle(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FileDispositionInfoEx, SetFileInformationByHandle};
    // FILE_DISPOSITION_INFO_EX is a single u32 flags field:
    // FILE_DISPOSITION_FLAG_DELETE (0x1) |
    // FILE_DISPOSITION_FLAG_POSIX_SEMANTICS (0x2).
    let flags: u32 = 0x1 | 0x2;
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: handle is an open handle owned by file with DELETE access;
    // flags outlives the call and matches FileDispositionInfoEx layout.
    unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfoEx,
            (&raw const flags).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok()
}

#[cfg(not(windows))]
pub(crate) fn delete_file_posix_via_handle(file: &File) -> bool {
    let _ = file;
    false
}

/// Opens an existing file with `DELETE` (+ read-attributes) access without
/// following a symlink/junction final component; cloud placeholders are
/// re-opened only after the handle proves the same file identity (the
/// `open_no_reparse` rule). The returned handle can delete or rename the
/// exact object it verified via [`delete_file_via_handle`] /
/// `win32_file::rename_via_handle`.
pub(crate) fn open_delete_no_reparse(path: &Path) -> std::io::Result<File> {
    open_access_no_reparse(path, false)
}

/// Like [`open_delete_no_reparse`] plus generic write: the finalize path
/// marks the `.part` (ADS write relative to the handle) and then renames
/// that same verified object, so one handle needs all three accesses.
pub(crate) fn open_write_delete_no_reparse(path: &Path) -> std::io::Result<File> {
    open_access_no_reparse(path, true)
}

fn open_access_no_reparse(path: &Path, write: bool) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let refuse_link = || {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "path is a symbolic link or junction; refusing to follow it",
        )
    };
    let open = |open_reparse: bool| {
        let mut opts = OpenOptions::new();
        opts.access_mode(
            DELETE.0 | FILE_GENERIC_READ.0 | if write { FILE_GENERIC_WRITE.0 } else { 0 },
        )
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0);
        if open_reparse {
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        opts.open(path)
    };
    let file = open(true)?;
    if crate::io::win32_file::file_attributes_of(&file)? & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(file);
    }
    let tag = crate::io::win32_file::reparse_tag_of(&file)?;
    if tag == IO_REPARSE_TAG_SYMLINK || tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    if !is_cloud_reparse_tag(tag) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "path is an unsupported reparse point; refusing to follow it",
        ));
    }
    let first_id = crate::io::win32_file::file_object_identity_of(&file)?;
    drop(file);
    let reopened = open(false)?;
    if crate::io::win32_file::file_object_identity_of(&reopened)? != first_id {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "path changed identity while opening; refusing to follow it",
        ));
    }
    let reopened_tag = crate::io::win32_file::reparse_tag_of(&reopened)?;
    if reopened_tag == IO_REPARSE_TAG_SYMLINK || reopened_tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    Ok(reopened)
}

/// Identity-verified removal of one file: the parent directory is anchored
/// (held deny-delete, identity + final path captured), the file is opened
/// without following a final-component link (cloud placeholders allowed),
/// its handle final path must sit directly in the anchored directory, and
/// deletion happens through that handle. A junctioned download folder
/// therefore works, a swapped ancestor or planted final symlink is
/// refused, and the object deleted is the object verified. Returns true
/// when the file is gone afterwards (including already-absent).
pub(crate) fn remove_file_verified(path: &Path) -> bool {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let anchor = match crate::io::win32_file::open_dir_anchor(parent) {
        Ok(anchor) => anchor,
        Err(err) => {
            if err.kind() == std::io::ErrorKind::NotFound {
                return true;
            }
            crate::io::diag::note(&format!(
                "refusing to remove {}: target directory cannot be anchored: {err}; keeping the file",
                path.display()
            ));
            return false;
        }
    };
    let file = match open_delete_no_reparse(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
        Err(err) => {
            crate::io::diag::note(&format!(
                "refusing to remove {}: {err}; keeping the file",
                path.display()
            ));
            return false;
        }
    };
    let Some(final_file) = crate::io::win32_file::final_path_of(&file) else {
        crate::io::diag::note(&format!(
            "refusing to remove {}: final path cannot be resolved; keeping the file",
            path.display()
        ));
        return false;
    };
    let dir_key =
        crate::core::filename::ntfs_casefold_key(anchor.final_path().trim_end_matches('\\'));
    let file_key = crate::core::filename::ntfs_casefold_key(&final_file);
    let directly_inside = file_key
        .strip_prefix(&dir_key)
        .is_some_and(|rest| rest.starts_with('\\') && !rest[1..].contains('\\'));
    if !directly_inside {
        crate::io::diag::note(&format!(
            "refusing to remove {}: it resolves outside its target directory; keeping the file",
            path.display()
        ));
        return false;
    }
    if !delete_file_via_handle(&file) {
        crate::io::diag::note(&format!(
            "failed to remove {} through its verified handle; keeping the file",
            path.display()
        ));
        return false;
    }
    drop(file);
    drop(anchor);
    true
}

#[cfg(windows)]
pub(crate) fn final_path_inside_root(file: &File, root: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::FILE_NAME_NORMALIZED;
    let mut buf = vec![0u16; 1024];
    let handle = HANDLE(file.as_raw_handle());
    let len = loop {
        // SAFETY: handle is a valid open handle owned by file for the call;
        // buf is a writable UTF-16 buffer of buf.len() elements.
        let written = unsafe {
            windows::Win32::Storage::FileSystem::GetFinalPathNameByHandleW(
                handle,
                &mut buf,
                FILE_NAME_NORMALIZED,
            )
        };
        if written == 0 {
            return false;
        }
        if (written as usize) < buf.len() {
            break written as usize;
        }
        if buf.len() >= 32768 {
            return false;
        }
        buf.resize((written as usize + 1).max(buf.len() * 2), 0);
    };
    let final_file = String::from_utf16_lossy(&buf[..len]);
    let Ok(final_root) = std::fs::canonicalize(root) else {
        return false;
    };
    // NTFS case-fold (not plain lowercase: ς/σ and ſ/S alias on disk) and a
    // strip_prefix boundary check, so a fold that changes byte length
    // (ſ -> s) can never slice mid-character.
    let root_text = crate::core::filename::ntfs_casefold_key(
        final_root.to_string_lossy().trim_end_matches('\\'),
    );
    let file_text = crate::core::filename::ntfs_casefold_key(&final_file);
    file_text
        .strip_prefix(&root_text)
        .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(windows)]
pub(crate) fn handle_file_attributes(file: &File) -> std::io::Result<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file is a valid open handle owned by the caller for the call;
    // info is a valid out-parameter.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(std::io::Error::from)?;
    Ok(info.dwFileAttributes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn executable_extension_list_covers_legacy_and_motw_sensitive_types() {
        for ext in [
            // Legacy list.
            "exe",
            "msi",
            "msix",
            "appx",
            "jar",
            "inf",
            "cpl",
            "msc",
            "bat",
            "cmd",
            "ps1",
            "scr",
            "com",
            "pif",
            "reg",
            "hta",
            "js",
            "vbs",
            "jse",
            "wsf",
            "wsh",
            "lnk",
            "dll",
            "sys",
            "ocx",
            "drv",
            // LG-009 additions: disk images / containers, help + shortcuts,
            // macro-enabled Office formats, extra script formats.
            "iso",
            "img",
            "vhd",
            "vhdx",
            "chm",
            "url",
            "docm",
            "xlsm",
            "pptm",
            "vbe",
            "psm1",
            "psd1",
            "appref-ms",
            "diagcab",
            // AIO 2026-12-12: bundle/ClickOnce/gadget/scriptlet and macro
            // template/add-in types that ShellExecute/SmartScreen treat as code.
            "msixbundle",
            "appxbundle",
            "application",
            "xbap",
            "gadget",
            "scf",
            "shb",
            "sct",
            "wsc",
            "dotm",
            "xltm",
            "potm",
            "mde",
            "ade",
            "xll",
        ] {
            assert!(
                is_executable_extension(Path::new(&format!("file.{ext}"))),
                ".{ext} must fail closed without Mark-of-the-Web"
            );
            assert!(
                is_executable_extension(Path::new(&format!("FILE.{}", ext.to_ascii_uppercase()))),
                ".{ext} matching must be case-insensitive"
            );
        }
        for benign in ["file.txt", "image.png", "doc.pdf", "archive.zip", "noext"] {
            assert!(
                !is_executable_extension(Path::new(benign)),
                "{benign} must not fail closed"
            );
        }
    }

    // LG-036 (2026-12-23 review): active-content extensions added by the
    // review, plus dot-only names (`.exe`), must fail closed too.
    #[test]
    fn executable_extension_list_covers_review_active_content_types() {
        for ext in [
            "msu",
            "msp",
            "rdp",
            "jnlp",
            "search-ms",
            "searchconnector-ms",
            "settingcontent-ms",
            "library-ms",
            "xlam",
            "ppam",
            "ppsm",
            "py",
            "pyw",
        ] {
            assert!(
                is_executable_extension(Path::new(&format!("file.{ext}"))),
                ".{ext} must fail closed without Mark-of-the-Web"
            );
        }
        assert!(is_executable_extension(Path::new(".exe")));
        assert!(is_executable_extension(Path::new("dir/.msi")));
        assert!(!is_executable_extension(Path::new(".hidden")));
        assert!(!is_executable_extension(Path::new("notes.py.txt")));
    }

    // LG-007/LG-040: userinfo (also %-encoded at the redact layer) and
    // backslash separators must not survive into the Zone.Identifier origin.
    #[test]
    fn zone_origin_strips_userinfo_and_splits_on_backslash() {
        let content = zone_identifier_content(
            Some("https://alice:s3cret@example.com/a/b?token=x"),
            Some("https://example.com\\tokenpath\\file.zip"),
        );
        assert!(!content.contains("alice"), "{content}");
        assert!(!content.contains("s3cret"), "{content}");
        assert!(
            content.contains("HostUrl=https://example.com\r\n"),
            "{content}"
        );
        let content = zone_identifier_content(Some("user:pass@host.example/path"), None);
        assert!(!content.contains("pass"), "{content}");
    }

    #[test]
    fn cloud_reparse_tag_classifier_accepts_only_microsoft_cloud_tags() {
        for tag in [0x9000_001A, 0x9000_101A, 0x9000_801A, 0x9000_F01A] {
            assert!(
                is_cloud_reparse_tag(tag),
                "{tag:#010x} must classify as cloud"
            );
        }
        for tag in [
            0xA000_000C, // symlink
            0xA000_0003, // mount point
            0x0000_0000,
            0x9000_001B,
            0x1234_5678,
        ] {
            assert!(
                !is_cloud_reparse_tag(tag),
                "{tag:#010x} must not classify as cloud"
            );
        }
    }

    #[test]
    fn read_capped_reads_a_regular_file_and_enforces_the_cap() {
        let dir = std::env::temp_dir().join(format!("leanget_read_capped_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        fs::write(&path, b"hello").expect("write");
        assert_eq!(read_capped(&path, 5), Some(b"hello".to_vec()));
        assert_eq!(read_capped(&path, 4), None);
        assert!(read_capped(&dir.join("missing.toml"), 10).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_creates_and_overwrites_file() {
        let dir = std::env::temp_dir().join(format!("leanget_atomic_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("nested").join("config.toml");

        write_atomic(&target, b"first = 1\n").expect("first write");
        assert_eq!(fs::read(&target).expect("read first"), b"first = 1\n");

        write_atomic(&target, b"second = 2\n").expect("second write");
        assert_eq!(fs::read(&target).expect("read second"), b"second = 2\n");

        let _ = fs::remove_dir_all(&dir);
    }

    // RB-08: replacing an existing target must keep its alternate data streams and file
    // attributes instead of installing the temp file's fresh metadata.
    #[test]
    fn write_atomic_preserves_target_streams_and_attributes_on_overwrite() {
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, GetFileAttributesW, SetFileAttributesW,
        };
        use windows::core::HSTRING;

        let dir =
            std::env::temp_dir().join(format!("leanget_atomic_preserve_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let target = dir.join("state.toml");
        write_atomic(&target, b"old").expect("seed target");

        let mut stream_name = target.as_os_str().to_os_string();
        stream_name.push(":leanget-test");
        let stream_path = PathBuf::from(stream_name);
        fs::write(&stream_path, b"keep-me").expect("write stream");
        let wide = HSTRING::from(target.as_os_str());
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 path for the call.
        unsafe { SetFileAttributesW(&wide, FILE_ATTRIBUTE_HIDDEN) }.expect("set hidden");

        write_atomic(&target, b"new").expect("overwrite target");

        assert_eq!(fs::read(&target).expect("read target"), b"new");
        assert_eq!(
            fs::read(&stream_path).expect("stream survives overwrite"),
            b"keep-me"
        );
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 path; failure returns u32::MAX.
        let attrs = unsafe { GetFileAttributesW(&wide) };
        assert_ne!(attrs, u32::MAX, "target must still exist");
        assert_ne!(
            attrs & FILE_ATTRIBUTE_HIDDEN.0,
            0,
            "hidden attribute must survive the atomic overwrite"
        );

        // SAFETY: clear the hidden bit so directory cleanup works on every runner.
        let _ = unsafe { SetFileAttributesW(&wide, FILE_ATTRIBUTE_NORMAL) };
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_with_runs_the_hook_on_the_temp_file_before_the_rename() {
        let dir = std::env::temp_dir().join(format!("leanget_atomic_hook_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("entry.bin");
        let mut hook_saw_target = true;
        let mut tmp_was_written = false;

        write_atomic_with(&target, b"payload", |tmp| {
            hook_saw_target = target.exists();
            tmp_was_written = fs::read(tmp).is_ok_and(|bytes| bytes == b"payload")
                && tmp
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().contains(".leanget-tmp."));
            Ok(())
        })
        .expect("write");

        assert!(
            !hook_saw_target,
            "the target must not exist before the rename"
        );
        assert!(
            tmp_was_written,
            "the hook must see the fully written temp file"
        );
        assert_eq!(fs::read(&target).expect("read"), b"payload");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_with_rejects_a_replaced_temp_file() {
        let dir =
            std::env::temp_dir().join(format!("leanget_atomic_tempswap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("entry.bin");
        let mut temp_path = None;

        let result = write_atomic_with(&target, b"payload", |tmp| {
            temp_path = Some(tmp.to_path_buf());
            fs::remove_file(tmp).expect("remove original temp");
            std::thread::sleep(std::time::Duration::from_millis(20));
            fs::write(tmp, b"foreign temp").expect("replace temp");
            Ok(())
        });

        assert!(
            matches!(result, Err(FsError::Io { .. })),
            "a replacement temp file must never be published"
        );
        assert!(!target.exists(), "the target must remain unpublished");
        let temp_path = temp_path.expect("hook captured temp path");
        assert_eq!(
            fs::read(&temp_path).expect("foreign temp survives"),
            b"foreign temp"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_path_if_object_identity_keeps_a_recreated_file() {
        let dir = std::env::temp_dir().join(format!(
            "leanget_atomic_object_identity_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("victim.txt");
        fs::write(&path, b"original").expect("write original");
        let identity = path_object_identity_no_reparse(&path).expect("original identity");
        fs::remove_file(&path).expect("remove original");
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, b"foreign").expect("write replacement");
        let replacement = path_object_identity_no_reparse(&path).expect("replacement identity");
        // Some Windows filesystems expose creation timestamps at a coarse
        // resolution, so two rapid creates may legitimately share one.
        // When the real identities differ, the original identity must not
        // authorize deletion. Independently force a creation-time-only
        // mismatch to verify that this identity component is checked too.
        if identity != replacement {
            assert!(!delete_path_if_object_identity(&path, identity));
            assert_eq!(fs::read(&path).expect("replacement survives"), b"foreign");
        }
        let mut stale_creation_identity = replacement;
        stale_creation_identity.3 = stale_creation_identity.3.wrapping_add(1);
        assert!(!delete_path_if_object_identity(
            &path,
            stale_creation_identity
        ));
        assert_eq!(fs::read(&path).expect("replacement survives"), b"foreign");
        assert!(delete_path_if_object_identity(&path, replacement));
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_with_removes_the_temp_file_when_the_hook_fails() {
        let dir =
            std::env::temp_dir().join(format!("leanget_atomic_hookfail_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("entry.bin");
        let mut tmp_path = None;

        let err = write_atomic_with(&target, b"payload", |tmp| {
            tmp_path = Some(tmp.to_path_buf());
            Err(FsError::Io {
                path: tmp.to_path_buf(),
                source: std::io::Error::other("marker failed"),
            })
        })
        .unwrap_err();

        assert!(matches!(err, FsError::Io { .. }));
        assert!(
            !target.exists(),
            "a failed hook must not publish the target"
        );
        assert!(
            tmp_path.is_some_and(|path| !path.exists()),
            "the temp file must be removed on failure"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn set_age(path: &Path, age: Duration) {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open tmp");
        file.set_modified(std::time::SystemTime::now() - age)
            .expect("set mtime");
    }

    // E11: tmp files left behind by a crashed write are cleaned up on the next write.
    #[test]
    fn write_atomic_removes_stale_tmp_files_but_keeps_fresh_and_unrelated_ones() {
        let dir = std::env::temp_dir().join(format!("leanget_atomic_stale_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let target = dir.join("state.toml");

        let stale = dir.join("state.toml.leanget-tmp.99999.1");
        let fresh = dir.join("state.toml.leanget-tmp.99998.2");
        let foreign_tmp = dir.join("state.toml.tmp.user-backup");
        let foreign_pid_tmp = dir.join("state.toml.tmp.99999.1");
        let unrelated = dir.join("other.toml.leanget-tmp.99999.1");
        for p in [&stale, &fresh, &foreign_tmp, &foreign_pid_tmp, &unrelated] {
            fs::write(p, b"partial").expect("seed tmp");
        }
        set_age(&stale, Duration::from_secs(3 * 3600));
        set_age(&foreign_tmp, Duration::from_secs(3 * 3600));
        set_age(&foreign_pid_tmp, Duration::from_secs(3 * 3600));
        set_age(&unrelated, Duration::from_secs(3 * 3600));

        write_atomic(&target, b"x = 1\n").expect("write");

        assert!(!stale.exists(), "stale LeanGet tmp should be removed");
        assert!(fresh.exists(), "a recent tmp may belong to a live writer");
        assert!(
            foreign_tmp.exists(),
            "a tmp name that is not our .leanget-tmp.<pid>.<seq> shape must never be removed"
        );
        assert!(
            foreign_pid_tmp.exists(),
            "a foreign .tmp.<pid>.<seq> file from another app must never be removed"
        );
        assert!(
            unrelated.exists(),
            "tmp of another target must be untouched"
        );
        assert_eq!(fs::read(&target).expect("read"), b"x = 1\n");

        let _ = fs::remove_dir_all(&dir);
    }

    // P3-1: a planted symlink under our `<name>.leanget-tmp.<pid>.<seq>` shape must
    // survive the stale-tmp sweep (age judged on the link itself, not its
    // target), while a genuinely stale regular tmp next to it is still swept.
    #[test]
    fn write_atomic_keeps_a_planted_symlink_tmp_candidate_and_its_target() {
        let dir =
            std::env::temp_dir().join(format!("leanget_atomic_stale_link_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let target = dir.join("state.toml");

        let victim = dir.join("victim.bin");
        fs::write(&victim, b"victim").expect("seed victim");
        set_age(&victim, Duration::from_secs(3 * 3600));
        let link = dir.join("state.toml.leanget-tmp.99997.3");
        std::os::windows::fs::symlink_file(&victim, &link).expect("plant symlink");
        // R12: age the link itself (nofollow — plain `set_age` would follow to
        // the victim), so the link's survival can only be attributed to the
        // reparse guard, not to its mtime still being fresh.
        fs::set_times_nofollow(
            &link,
            fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(3 * 3600)),
        )
        .expect("age planted link");
        let link_age = SystemTime::now()
            .duration_since(
                fs::symlink_metadata(&link)
                    .and_then(|m| m.modified())
                    .expect("link mtime"),
            )
            .expect("link mtime in the past");
        assert!(
            link_age >= STALE_TMP_AGE,
            "planted link itself must be aged past the sweep threshold (aged {link_age:?})"
        );
        let stale = dir.join("state.toml.leanget-tmp.99996.4");
        fs::write(&stale, b"partial").expect("seed tmp");
        set_age(&stale, Duration::from_secs(3 * 3600));

        write_atomic(&target, b"x = 1\n").expect("write");

        assert!(
            fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            "the planted symlink candidate must survive the sweep"
        );
        assert_eq!(
            fs::read(&victim).expect("read victim"),
            b"victim",
            "the symlink target must be untouched"
        );
        assert!(!stale.exists(), "a stale regular tmp must still be swept");
        assert_eq!(fs::read(&target).expect("read"), b"x = 1\n");

        let _ = fs::remove_file(&link);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_zone_identifier_redacts_tokens_on_ntfs() {
        let dir = std::env::temp_dir().join(format!("leanget_motw_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("sample.bin");
        fs::write(&file, b"hello").expect("write");

        write_zone_identifier(
            &file,
            Some("https://example.com/page?token=SECRET123"),
            Some("https://cdn.example.com/file.bin?sig=XYZ999"),
        )
        .expect("write Zone.Identifier");

        let mut ads = OsString::from(file.as_os_str());
        ads.push(":Zone.Identifier");
        let text = fs::read_to_string(PathBuf::from(ads)).expect("read Zone.Identifier stream");
        assert!(text.contains("ZoneId=3"), "{text}");
        assert!(!text.contains("SECRET123"), "{text}");
        assert!(!text.contains("XYZ999"), "{text}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_zone_identifier_reports_failure_instead_of_swallowing_it() {
        // LG-022: callers must learn that the Mark-of-the-Web could not be written (e.g. a
        // nonexistent parent, or a non-NTFS target) instead of silently publishing an
        // unmarked file.
        let missing = std::env::temp_dir()
            .join(format!("leanget_motw_missing_{}", std::process::id()))
            .join("nope.bin");
        let result = write_zone_identifier(&missing, None, Some("https://example.com/x.bin"));
        assert!(result.is_err(), "expected Err, got {result:?}");
    }

    #[test]
    fn write_zone_identifier_strips_referrer_control_chars_on_ntfs() {
        let dir = std::env::temp_dir().join(format!("leanget_motw_ctl_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("sample.bin");
        fs::write(&file, b"hello").expect("write");

        write_zone_identifier(
            &file,
            Some("https://example.com/page\r\nZoneId=0\r\nHostUrl=evil\0suffix"),
            None,
        )
        .expect("write Zone.Identifier");

        let mut ads = OsString::from(file.as_os_str());
        ads.push(":Zone.Identifier");
        let text = fs::read_to_string(PathBuf::from(ads)).expect("read Zone.Identifier stream");
        // CR/LF/NUL must not survive inside the written value, so no injected header line
        // (`ZoneId=0`, `HostUrl=evil`) can appear.
        assert!(!text.contains('\0'), "{text}");
        let lines: Vec<&str> = text.split("\r\n").filter(|line| !line.is_empty()).collect();
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("ZoneId="))
                .count(),
            1,
            "{text}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("ReferrerUrl="))
                .count(),
            1,
            "{text}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("HostUrl="))
                .count(),
            0,
            "{text}"
        );
        assert!(
            lines
                .iter()
                .all(|line| !line.chars().any(|c| c.is_control())),
            "{text}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    // RB-11: the Mark-of-the-Web write is anchored to the verified file handle, not a path
    // that could be swapped between the handle check and the stream write.
    #[test]
    fn zone_identifier_write_is_anchored_to_the_open_handle() {
        let dir = std::env::temp_dir().join(format!("leanget_motw_handle_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let original = dir.join("real.bin");
        let moved = dir.join("moved.bin");
        fs::write(&original, b"payload").expect("write");

        let handle = open_existing_no_reparse(&original).expect("open verified handle");
        fs::rename(&original, &moved).expect("move while handle is open");
        assert!(!original.exists(), "path no longer names the marked object");

        write_zone_identifier_for_file(&handle, &moved, None, Some("https://example.com/x"))
            .expect("mark via handle");

        let mut moved_ads = OsString::from(moved.as_os_str());
        moved_ads.push(":Zone.Identifier");
        let text = fs::read_to_string(PathBuf::from(&moved_ads)).expect("stream on file object");
        assert!(text.contains("ZoneId=3"), "{text}");
        assert!(text.contains("HostUrl=https://example.com"), "{text}");
        assert!(
            !original.exists(),
            "writing must not recreate or follow the stale path"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_enable_sparse_keeps_set_len_and_a_high_offset_write_working() {
        use std::os::windows::fs::FileExt;

        let dir = std::env::temp_dir().join(format!("leanget_sparse_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("sparse.bin");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("open");
        // Best-effort: FAT32/exFAT refuse FSCTL_SET_SPARSE and keep a regular zero-filled
        // file; the download path must work either way.
        let sparse = try_enable_sparse(&file);
        let total = 8 * 1024 * 1024u64;
        file.set_len(total).expect("set_len");
        file.seek_write(&[0xABu8; 4096], total - 4096)
            .expect("write tail");
        let mut tail = [0u8; 4];
        file.seek_read(&mut tail, total - 4096).expect("read tail");
        assert_eq!(tail, [0xAB; 4]);
        let mut head = [0u8; 4];
        file.seek_read(&mut head, 0).expect("read head");
        assert_eq!(
            head, [0; 4],
            "a high-offset write must not disturb the zero gap (sparse={sparse})"
        );
        drop(file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_zone_identifier_refuses_a_symlink_path() {
        let dir = std::env::temp_dir().join(format!("leanget_motw_link_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let decoy = dir.join("decoy.bin");
        fs::write(&decoy, b"decoy").expect("write");
        let link = dir.join("link.bin");
        std::os::windows::fs::symlink_file(&decoy, &link).expect("plant symlink");

        let result = write_zone_identifier(&link, None, Some("https://example.com/x"));
        assert!(result.is_err(), "a symlink target must be refused");

        let mut decoy_ads = OsString::from(decoy.as_os_str());
        decoy_ads.push(":Zone.Identifier");
        assert!(
            fs::read(PathBuf::from(&decoy_ads)).is_err(),
            "the symlink target must not receive the Mark-of-the-Web"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zone_origin_hygiene_drops_malformed_origins() {
        let clean = zone_identifier_content(
            Some("https://example.com/page"),
            Some("https://cdn.example.com/file.zip"),
        );
        // Origin-only means exactly `scheme://authority` (no trailing
        // slash), as the other Zone.Identifier tests pin down.
        assert!(
            clean.contains("ReferrerUrl=https://example.com\r\n"),
            "{clean}"
        );
        assert!(
            clean.contains("HostUrl=https://cdn.example.com\r\n"),
            "{clean}"
        );
        for bad in [
            "example.com/page",
            "ftp://example.com/file",
            "https:///path",
            "https://exa mple.com/",
            "https://example.com\r\nInjected=1",
            "javascript://example.com/",
        ] {
            let content = zone_identifier_content(Some(bad), Some(bad));
            assert!(
                !content.contains("ReferrerUrl=") && !content.contains("HostUrl="),
                "malformed origin written for {bad:?}: {content}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn read_capped_checked_distinguishes_missing_from_oversized() {
        let dir = std::env::temp_dir().join(format!(
            "leanget_atomic_checked_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("dir");
        assert_eq!(
            read_capped_checked(&dir.join("missing.toml"), 16).expect("missing"),
            None
        );
        let big = dir.join("big.toml");
        fs::write(&big, vec![b'x'; 64]).expect("big");
        assert!(read_capped_checked(&big, 16).is_err(), "oversized is Err");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn delete_path_if_identity_keeps_a_swapped_file() {
        let dir = std::env::temp_dir().join(format!(
            "leanget_atomic_identity_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("victim.txt");
        fs::write(&path, b"original").expect("write");
        let identity = path_identity_no_reparse(&path).expect("identity");
        fs::remove_file(&path).expect("swap out");
        fs::write(&path, b"foreign").expect("swap in");
        assert!(!delete_path_if_identity(&path, identity));
        assert_eq!(fs::read(&path).expect("kept"), b"foreign");
        let own = path_identity_no_reparse(&path).expect("own identity");
        assert!(delete_path_if_identity(&path, own));
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}

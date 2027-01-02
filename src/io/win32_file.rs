//! Safe `&File`-based wrappers over the Win32 file-handle queries the core
//! extraction/update paths need (R11 FFI containment): every `unsafe` FFI
//! block for these calls lives here in `io`, so `core`/`ui` stay free of
//! production `unsafe`. Callers pass a live open `File` they own; the
//! wrappers borrow its handle only for the call duration.

use std::fs::File;
use std::os::windows::io::AsRawHandle;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_TAG_INFO, FILE_DISPOSITION_INFO,
    FILE_NAME_NORMALIZED, FileAttributeTagInfo, FileDispositionInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, SetFileInformationByHandle,
};

/// Marks the file behind `file` for deletion through the handle itself
/// (`FileDispositionInfo`), so removing it never follows a swapped path.
/// `file` must have been opened with `DELETE` access. Best effort: returns
/// `false` when the marking call fails.
#[allow(dead_code)]
pub(crate) fn delete_via_handle(file: &File) -> bool {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: `handle` is an open handle owned by `file` with `DELETE` access;
    // `disposition` outlives the call and matches `FileDispositionInfo`'s layout.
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

/// Final (junction/symlink-resolved, `FILE_NAME_NORMALIZED`) path of the file
/// behind `file`, or `None` when the OS cannot report it (fails closed).
/// The buffer grows until the path fits, capped at 32 Ki elements.
pub(crate) fn final_path_of(file: &File) -> Option<String> {
    // FILE_NAME_NORMALIZED: the returned path resolves junctions and symlinks.
    let mut buf = vec![0u16; 1024];
    let handle = HANDLE(file.as_raw_handle());
    let len = loop {
        // SAFETY: `handle` is a valid open file handle owned by `file` for the call;
        // `buf` is a writable UTF-16 buffer of `buf.len()` elements.
        let written = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, FILE_NAME_NORMALIZED) };
        if written == 0 {
            return None;
        }
        if (written as usize) < buf.len() {
            break written as usize;
        }
        if buf.len() >= 32768 {
            return None;
        }
        buf.resize((written as usize + 1).max(buf.len() * 2), 0);
    };
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// `dwFileAttributes` of the open file behind `file`.
pub(crate) fn file_attributes_of(file: &File) -> std::io::Result<u32> {
    Ok(file_information_of(file)?.dwFileAttributes)
}

/// `(volume serial, file index high, file index low)` of the open file behind
/// `file`: the identity used to prove a re-opened handle is the same file object.
pub(crate) fn file_id_of(file: &File) -> std::io::Result<(u32, u32, u32)> {
    let info = file_information_of(file)?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

/// Stable short-lived identity for a file object, including its creation time.
/// The timestamp prevents a recently deleted file's reused file ID from
/// authorizing cleanup of a newly created replacement.
pub(crate) type FileObjectIdentity = (u32, u32, u32, u64);

pub(crate) fn file_object_identity_of(file: &File) -> std::io::Result<FileObjectIdentity> {
    let info = file_information_of(file)?;
    let created = (u64::from(info.ftCreationTime.dwHighDateTime as u32) << 32)
        | u64::from(info.ftCreationTime.dwLowDateTime as u32);
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        created,
    ))
}

/// Reparse tag of the open file behind `file`, via `GetFileInformationByHandleEx`.
pub(crate) fn reparse_tag_of(file: &File) -> std::io::Result<u32> {
    let handle = HANDLE(file.as_raw_handle());
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `handle` is a valid open file handle owned by `file` for the call;
    // `info` is a correctly sized out-parameter for `FileAttributeTagInfo`.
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

fn file_information_of(file: &File) -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` is a valid open handle owned by the caller for the call;
    // `info` is a valid out-parameter for `GetFileInformationByHandle`.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(std::io::Error::from)?;
    Ok(info)
}

/// Identity of a directory object: volume serial + file index. Two opens of
/// the same directory (through any junction spelling) share it; a swapped
/// junction or a renamed-away-and-recreated folder does not.
pub(crate) type DirIdentity = (u32, u32, u32);

/// An open handle anchoring a target directory. The share mode grants read
/// and write but NOT delete, so while the anchor lives the directory itself
/// cannot be renamed or deleted out from under a claim/rename/delete
/// sequence — an ancestor junction swap or folder rename mid-finalize
/// fails at the OS instead of silently redirecting the operation into a
/// foreign folder. The junction (if any) is followed on open, so the
/// identity is the real directory's.
pub(crate) struct DirAnchor {
    // Held purely for its share-mode semantics (deny-delete on the dir).
    _file: File,
    identity: DirIdentity,
    final_path: String,
}

impl DirAnchor {
    pub(crate) fn identity(&self) -> DirIdentity {
        self.identity
    }

    pub(crate) fn final_path(&self) -> &str {
        &self.final_path
    }

    /// True when `path` still names this same directory object.
    pub(crate) fn still_names(&self, path: &std::path::Path) -> bool {
        dir_identity(path).is_some_and(|identity| identity == self.identity)
    }
}

pub(crate) fn open_dir_anchor(path: &std::path::Path) -> std::io::Result<DirAnchor> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)?;
    let identity = file_id_of(&file)?;
    let final_path = final_path_of(&file).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "could not resolve the target directory's final path",
        )
    })?;
    Ok(DirAnchor {
        _file: file,
        identity,
        final_path,
    })
}

/// Identity of the directory `path` currently names, or `None` when it
/// cannot be opened/resolved (missing, renamed away, not a directory).
/// The probe handle is dropped immediately; use [`open_dir_anchor`] to
/// hold the directory still across a critical section.
pub(crate) fn dir_identity(path: &std::path::Path) -> Option<DirIdentity> {
    open_dir_anchor(path).ok().map(|anchor| anchor.identity)
}

/// NT-namespace spelling of an absolute Win32 path for `FileRenameInfo`
/// (`\??\C:\...`, `\??\UNC\server\share\...`). `None` for relative or
/// device paths, which handle-rename must never guess at.
fn nt_rename_path(path: &std::path::Path) -> Option<String> {
    let text = path.to_str()?;
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\??\UNC\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return Some(format!(r"\??\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\") {
        // Plain UNC \\server\share\... (device \\.\ and \\?\ handled above;
        // a leading \\.\ must not become a rename target).
        if rest.starts_with(r".\") {
            return None;
        }
        return Some(format!(r"\??\UNC\{rest}"));
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return Some(format!(r"\??\{}", text.replace('/', "\\")));
    }
    None
}

/// Renames the file behind `file` to `new_path` through the handle itself
/// (`FileRenameInfo`), so the object renamed is provably the one the
/// caller verified — a name swapped in after the identity check is left
/// untouched instead of being published. With `replace == false` an
/// existing target (foreign file planted in the gap) fails the rename
/// instead of being overwritten. `file` needs `DELETE` access.
pub(crate) fn rename_via_handle(
    file: &File,
    new_path: &std::path::Path,
    replace: bool,
) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{FILE_RENAME_INFO, FileRenameInfo};
    let nt_path = nt_rename_path(new_path).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rename target is not an absolute disk or UNC path",
        )
    })?;
    let name: Vec<u16> = nt_path.encode_utf16().collect();
    let name_offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    // +1 u16: keep a NUL terminator inside the allocation after the name.
    // The Win32 layer above NtSetInformationFile measures this field as a
    // string in some paths; an exact-fit buffer lets it read heap garbage
    // past FileNameLength and append it to the created name.
    let total = name_offset + (name.len() + 1) * std::mem::size_of::<u16>();
    let file_name_bytes = u32::try_from(name.len() * std::mem::size_of::<u16>()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rename target path exceeds Win32 length limit",
        )
    })?;
    let total_u32 = u32::try_from(total).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rename info buffer exceeds Win32 length limit",
        )
    })?;
    // WHY: Vec<u8> only guarantees byte alignment; FILE_RENAME_INFO contains
    // a HANDLE and therefore needs native-word-aligned backing storage.
    let mut storage = vec![0usize; total.div_ceil(std::mem::size_of::<usize>())];
    let buffer = storage.as_mut_ptr().cast::<u8>();
    // SAFETY: `storage` is zeroed, aligned to `align_of::<usize>()` (>= `align_of::<FILE_RENAME_INFO>()`),
    // and holds at least `total` bytes including the trailing NUL UTF-16 code unit.
    // The header and UTF-16 name are non-overlapping and initialized before Win32 sees `buffer`.
    unsafe {
        let info = buffer.cast::<FILE_RENAME_INFO>();
        (*info).Anonymous.ReplaceIfExists = replace;
        (*info).RootDirectory = HANDLE::default();
        (*info).FileNameLength = file_name_bytes;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            buffer.add(name_offset).cast::<u16>(),
            name.len(),
        );
    }
    // SAFETY: `file` is a valid open handle with DELETE access owned by the
    // caller; `buffer` holds a fully initialized FILE_RENAME_INFO of
    // `total_u32` bytes and outlives the call.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileRenameInfo,
            buffer.cast(),
            total_u32,
        )
    }
    .map_err(std::io::Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nt_rename_path_covers_disk_unc_and_verbatim() {
        assert_eq!(
            nt_rename_path(std::path::Path::new(r"C:\Downloads\a.zip")).as_deref(),
            Some(r"\??\C:\Downloads\a.zip")
        );
        assert_eq!(
            nt_rename_path(std::path::Path::new(r"\\nas\share\a.zip")).as_deref(),
            Some(r"\??\UNC\nas\share\a.zip")
        );
        assert_eq!(
            nt_rename_path(std::path::Path::new(r"\\?\C:\Downloads\a.zip")).as_deref(),
            Some(r"\??\C:\Downloads\a.zip")
        );
        assert_eq!(
            nt_rename_path(std::path::Path::new(r"\\?\UNC\nas\share\a.zip")).as_deref(),
            Some(r"\??\UNC\nas\share\a.zip")
        );
        assert_eq!(
            nt_rename_path(std::path::Path::new(r"relative\a.zip")),
            None
        );
        assert_eq!(
            nt_rename_path(std::path::Path::new(r"\\.\PhysicalDrive0")),
            None
        );
    }

    #[test]
    fn rename_via_handle_names_stay_exact_under_concurrency() {
        let base = std::env::temp_dir().join(format!("leanget_probe_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir");
        let mut handles = Vec::new();
        for t in 0..8u32 {
            let base = base.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..100u32 {
                    // heap churn mimicking concurrent engine allocations
                    let mut churn = Vec::with_capacity(4096);
                    churn.resize(4096, (i & 0xff) as u8);
                    std::hint::black_box(&churn);
                    let src = base.join(format!("src-{t}-{i}.bin"));
                    std::fs::write(&src, b"x").expect("write");
                    let file =
                        crate::io::atomic_fs::open_write_delete_no_reparse(&src).expect("open");
                    let dest_name = format!("payload-{t}-{i}.bin");
                    let dest = base.join(&dest_name);
                    rename_via_handle(&file, &dest, false).expect("rename");
                    let fin = final_path_of(&file).expect("final path");
                    assert!(
                        fin.ends_with(&dest_name),
                        "thread {t} iter {i}: final path {fin:?} does not end with {dest_name:?}"
                    );
                    assert!(dest.is_file(), "thread {t} iter {i}: dest missing");
                    drop(file);
                }
            }));
        }
        for h in handles {
            h.join().expect("worker");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dir_anchor_identity_survives_reopen_and_rejects_other_dirs() {
        let base = std::env::temp_dir().join(format!("leanget_anchor_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let one = base.join("one");
        let two = base.join("two");
        std::fs::create_dir_all(&one).expect("one");
        std::fs::create_dir_all(&two).expect("two");
        let anchor = open_dir_anchor(&one).expect("anchor");
        assert!(anchor.still_names(&one));
        assert!(!anchor.still_names(&two));
        assert_eq!(dir_identity(&one), Some(anchor.identity()));
        drop(anchor);
        let _ = std::fs::remove_dir_all(&base);
    }
}

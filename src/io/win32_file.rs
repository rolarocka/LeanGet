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

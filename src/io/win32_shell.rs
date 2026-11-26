use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, HWND};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SHGetDesktopFolder,
    SHOpenFolderAndSelectItems, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWDEFAULT;
use windows::core::{HSTRING, PWSTR, w};

use crate::io::win32_window::ComStaGuard;

#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error("Win32 shell error: {0}")]
    Win32(#[from] windows::core::Error),
    #[error("failed to open target folder: {0}")]
    OpenFolder(String),
}

struct CoTaskMemGuard(*mut c_void);

impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by a Shell/COM allocator requiring `CoTaskMemFree`.
            unsafe {
                CoTaskMemFree(Some(self.0));
            }
        }
    }
}

/// Opens a native Win32 folder picker (`IFileOpenDialog` with `FOS_PICKFOLDERS`).
/// Returns `Ok(None)` if the user cancels the dialog.
pub fn pick_folder(owner_hwnd: Option<isize>) -> Result<Option<PathBuf>, ShellError> {
    let _com = ComStaGuard::init();
    // SAFETY: Runs the standard `FileOpenDialog` modal on an initialized COM STA thread.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
        let opts = dialog.GetOptions()?;
        dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;

        let hwnd = owner_hwnd.map(|h| HWND(h as *mut _));
        match dialog.Show(hwnd) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(ShellError::Win32(err)),
        }

        let item = dialog.GetResult()?;
        let raw_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let _guard = CoTaskMemGuard(raw_pwstr.0.cast());
        let path_str = raw_pwstr.to_string().unwrap_or_default();
        if path_str.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(path_str)))
        }
    }
}

/// Opens Windows Explorer with `target` selected (`SHOpenFolderAndSelectItems`), falling back
/// to opening the parent directory if the exact file cannot be selected.
pub fn reveal_in_explorer(target: &Path) -> Result<(), ShellError> {
    let Some(dir) = target.parent() else {
        return open_folder_in_explorer(target);
    };

    let _com = ComStaGuard::init();
    // SAFETY: Uses `IShellFolder::ParseDisplayName` on the desktop root and frees both
    // allocated `ITEMIDLIST`s via `CoTaskMemGuard` on scope exit.
    unsafe {
        let desktop = SHGetDesktopFolder()?;

        let mut dir_item: *mut ITEMIDLIST = std::ptr::null_mut();
        desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(dir.as_os_str()),
            None,
            &mut dir_item,
            std::ptr::null_mut(),
        )?;
        let _dir_guard = CoTaskMemGuard(dir_item.cast());

        let mut file_item: *mut ITEMIDLIST = std::ptr::null_mut();
        if desktop
            .ParseDisplayName(
                HWND::default(),
                None,
                &HSTRING::from(target.as_os_str()),
                None,
                &mut file_item,
                std::ptr::null_mut(),
            )
            .is_err()
        {
            return open_folder_in_explorer(dir);
        }
        let _file_guard = CoTaskMemGuard(file_item.cast());

        let selection = [file_item.cast_const()];
        match SHOpenFolderAndSelectItems(dir_item.cast_const(), Some(&selection), 0) {
            Ok(()) => Ok(()),
            Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                open_folder_in_explorer(dir)
            }
            Err(err) => Err(ShellError::Win32(err)),
        }
    }
}

/// Describes a failing `ShellExecuteW` return value (`<= 32` is an `SE_ERR_*` / Win32 error code;
/// it does not set `GetLastError`).
fn shell_execute_failure(code: isize) -> String {
    let reason = match code {
        0 => "out of memory or resources",
        2 => "file not found",
        3 => "path not found",
        5 => "access denied",
        8 => "out of memory",
        26 => "sharing violation",
        27 => "incomplete or invalid file association",
        28 => "DDE timeout",
        29 => "DDE failed",
        30 => "DDE busy",
        31 => "no application associated",
        32 => "DLL not found",
        _ => "unknown error",
    };
    format!("ShellExecuteW failed with code {code}: {reason}")
}

pub fn open_folder_in_explorer(dir: &Path) -> Result<(), ShellError> {
    open_with_shell(dir)
}

/// Opens `target` with its associated Windows default application (`ShellExecuteW("open")`).
pub fn open_file(target: &Path) -> Result<(), ShellError> {
    open_with_shell(target)
}

fn open_with_shell(path: &Path) -> Result<(), ShellError> {
    // WHY: `ShellExecuteW` requires COM to be initialized on the calling thread (MSDN); the guard
    // is a no-op refcount bump when the caller already initialized it.
    let _com = ComStaGuard::init();
    let target = HSTRING::from(path.as_os_str());
    // SAFETY: `ShellExecuteW` with `"open"` and null-terminated `HSTRING` path.
    let ret = unsafe { ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWDEFAULT) };
    let code = ret.0 as isize;
    if code <= 32 {
        Err(ShellError::OpenFolder(shell_execute_failure(code)))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_execute_failure_reports_the_return_code_not_last_error() {
        let msg = shell_execute_failure(2);
        assert!(msg.contains("code 2") && msg.contains("file not found"), "{msg}");
        let msg = shell_execute_failure(31);
        assert!(msg.contains("no application associated"), "{msg}");
        assert!(shell_execute_failure(999).contains("unknown error"));
    }
}

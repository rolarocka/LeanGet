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

pub fn open_folder_in_explorer(dir: &Path) -> Result<(), ShellError> {
    let target = HSTRING::from(dir.as_os_str());
    // SAFETY: `ShellExecuteW` with `"open"` and null-terminated `HSTRING` path.
    let ret = unsafe { ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWDEFAULT) };
    if (ret.0 as isize) <= 32 {
        Err(ShellError::OpenFolder(
            std::io::Error::last_os_error().to_string(),
        ))
    } else {
        Ok(())
    }
}

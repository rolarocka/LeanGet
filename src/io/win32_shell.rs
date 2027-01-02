use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, HWND};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FOF_NO_UI, FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    FileOpenDialog, FileOperation, IFileOpenDialog, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SHGetDesktopFolder,
    SHOpenFolderAndSelectItems, SIGDN_FILESYSPATH, ShellExecuteW, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWDEFAULT;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::io::win32_window::{ComStaGuard, checked_hwnd};

#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error("Win32 shell error: {0}")]
    Win32(#[from] windows::core::Error),
    #[error("folder picker returned an invalid UTF-16 path: {0}")]
    InvalidUtf16(#[from] std::string::FromUtf16Error),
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
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("pick-folder") {
        let _ = owner_hwnd;
        return Ok(None);
    }
    let _com = ComStaGuard::init()?;
    // SAFETY: Runs the standard `FileOpenDialog` modal on an initialized COM STA thread.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
        let opts = dialog.GetOptions()?;
        dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;

        // Validate the captured owner (the settings window may be gone by
        // the time the picker thread runs); a stale HWND just degrades to
        // an ownerless dialog instead of failing the Show call.
        let hwnd = owner_hwnd.and_then(checked_hwnd);
        match dialog.Show(hwnd) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(ShellError::Win32(err)),
        }

        let item = dialog.GetResult()?;
        let raw_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let _guard = CoTaskMemGuard(raw_pwstr.0.cast());
        // Decode failure is an error, not a cancel: conflating the two
        // would silently swallow the user's folder choice.
        let path_str = raw_pwstr.to_string()?;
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
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("reveal-in-explorer") {
        let _ = target;
        return Ok(());
    }
    let Some(dir) = target.parent() else {
        return open_folder_in_explorer(target);
    };

    let _com = ComStaGuard::init()?;
    // SAFETY: Uses `IShellFolder::ParseDisplayName` on the desktop root and frees both
    // allocated `ITEMIDLIST`s via `CoTaskMemGuard` on scope exit. On failure each guard
    // is nulled before returning because the out-param is undefined. `SHOpenFolderAndSelectItems`
    // only borrows `dir_item` and `selection` for the duration of the call.
    unsafe {
        let desktop = SHGetDesktopFolder()?;

        let mut dir_item: *mut ITEMIDLIST = std::ptr::null_mut();
        let dir_parse = desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(shell_path(dir).as_os_str()),
            None,
            &mut dir_item,
            std::ptr::null_mut(),
        );
        // Guard installed before propagation. On failure the out-param is
        // undefined (untouched, nulled, or garbage): never free it — a
        // possible leaked allocation beats an invalid free.
        let mut _dir_guard = CoTaskMemGuard(dir_item.cast());
        if dir_parse.is_err() {
            _dir_guard.0 = std::ptr::null_mut();
            dir_parse?;
        }

        let mut file_item: *mut ITEMIDLIST = std::ptr::null_mut();
        let file_parse = desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(shell_path(target).as_os_str()),
            None,
            &mut file_item,
            std::ptr::null_mut(),
        );
        let mut _file_guard = CoTaskMemGuard(file_item.cast());
        if file_parse.is_err() {
            _file_guard.0 = std::ptr::null_mut();
            return open_folder_in_explorer(dir);
        }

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
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("open-folder") {
        let _ = dir;
        return Ok(());
    }
    // LG-041: ShellExecute open on a regular file would launch its editor,
    // not reveal a folder; fail closed instead.
    if !dir.is_dir() {
        return Err(ShellError::OpenFolder(format!(
            "not a folder: {}",
            dir.display()
        )));
    }
    open_with_shell(dir)
}

/// Opens `target` with its associated Windows default application (`ShellExecuteW("open")`).
pub fn open_file(target: &Path) -> Result<(), ShellError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("open-file") {
        let _ = target;
        return Ok(());
    }
    open_with_shell(target)
}

/// Runs a Win32 shell action on a dedicated background thread so `ShellExecuteW` /
/// `SHOpenFolderAndSelectItems` COM/message pumping can never re-enter GPUI's UI thread
/// (`RefCell` borrow panic -> process abort).
fn spawn_shell_action(name: &'static str, action: impl FnOnce() + Send + 'static) {
    // LG-024: a failed thread spawn must not silently swallow the user's click.
    if let Err(err) = std::thread::Builder::new().name(name.into()).spawn(action) {
        crate::io::diag::note(&format!(
            "could not start shell action thread {name}: {err}"
        ));
    }
}

/// Non-blocking `open_folder_in_explorer` safe to call from GPUI event handlers.
pub fn open_folder_in_explorer_async(dir: PathBuf) {
    spawn_shell_action("leanget-shell-folder", move || {
        let _ = open_folder_in_explorer(&dir);
    });
}

/// Non-blocking `open_file` safe to call from GPUI event handlers.
pub fn open_file_async(target: PathBuf) {
    spawn_shell_action("leanget-shell-open", move || {
        let _ = open_file(&target);
    });
}

/// Non-blocking `reveal_in_explorer` safe to call from GPUI event handlers.
pub fn reveal_in_explorer_async(target: PathBuf) {
    spawn_shell_action("leanget-shell-reveal", move || {
        if reveal_in_explorer(&target).is_err() {
            if target.is_dir() {
                let _ = open_folder_in_explorer(&target);
            } else if let Some(parent) = target.parent() {
                let _ = open_folder_in_explorer(parent);
            }
        }
    });
}

/// Non-blocking `open_url_in_browser` safe to call from GPUI event handlers.
pub fn open_url_in_browser_async(url: String) {
    spawn_shell_action("leanget-shell-url", move || {
        let _ = open_url_in_browser(&url);
    });
}

/// Opens an `http://` or `https://` URL in the user's default browser.
pub fn open_url_in_browser(url: &str) -> Result<(), ShellError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("open-url-in-browser") {
        let _ = url;
        return Ok(());
    }
    let trimmed = url.trim();
    // LG-046: URL schemes are case-insensitive.
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(ShellError::OpenFolder(
            "only http:// and https:// URLs can be opened".to_string(),
        ));
    }
    let _com = ComStaGuard::init()?;
    let wide = HSTRING::from(trimmed);
    // SAFETY: `wide` is an initialized NUL-terminated HTTP(S) URL `HSTRING` passed to
    // `ShellExecuteW` on an initialized COM STA thread; return values `<= 32` are errors.
    let ret = unsafe { ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOWDEFAULT) };
    let code = ret.0 as isize;
    if code <= 32 {
        Err(ShellError::OpenFolder(shell_execute_failure(code)))
    } else {
        Ok(())
    }
}

fn encode_double_nul_utf16(path: &Path) -> Vec<u16> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0);
    wide
}

/// Cloud-filter (`IO_REPARSE_TAG_CLOUD*`, provider digit in bits 12-15) and
/// WOF (`IO_REPARSE_TAG_WOF`, compact/compressed files) reparse points name
/// the file itself, not another location: recycling through them is the
/// normal Explorer path for OneDrive placeholders and compressed files.
/// Every other reparse tag (symlink, junction/mount, dedup, …) is refused.
fn is_cloud_or_wof_tag(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A || tag == 0x8000_0017
}

/// Reparse tag of `component` itself (opened without following it), or
/// `None` when it cannot be proven — callers fail closed on `None`.
fn component_reparse_tag(component: &Path) -> Option<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(component)
        .ok()?;
    crate::io::win32_file::reparse_tag_of(&file).ok()
}

/// Returns the first component of `path` (the final component first, then
/// each ancestor) that must stop a recycle: a symlink/junction/other
/// non-cloud reparse point, or a component whose metadata cannot be read
/// at all (fail closed — an unreadable ancestor is not proof of safety).
/// Cloud/WOF reparse points are the file itself and pass.
fn reparse_component(path: &Path) -> Option<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    for component in path.ancestors() {
        if component.as_os_str().is_empty() {
            continue;
        }
        let meta = match component.symlink_metadata() {
            Ok(meta) => meta,
            // The root/prefix of an absolute path may not answer metadata on
            // every volume; anything below it failing is fail-closed.
            Err(_) if component.parent().is_none() => continue,
            Err(_) => return Some(component.to_path_buf()),
        };
        if meta.file_type().is_symlink()
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            match component_reparse_tag(component) {
                Some(tag) if is_cloud_or_wof_tag(tag) && !meta.file_type().is_symlink() => {}
                _ => return Some(component.to_path_buf()),
            }
        }
    }
    None
}

/// Progress sink that makes the recycle-or-abort contract explicit:
/// `FOFX_RECYCLEONDELETE` alone is documented to *request* recycling, so
/// the sink inspects the `TSF_DELETE_RECYCLE_IF_POSSIBLE` flag the shell
/// actually passes to `PreDeleteItem` and aborts the operation when it is
/// absent (the delete would be permanent: no Recycle Bin on the volume,
/// quota, …). It also re-verifies the file identity at delete time when
/// the caller captured one, so a swap after the pre-check aborts instead
/// of recycling a foreign file.
#[windows::core::implement(IFileOperationProgressSink)]
struct RecycleSink {
    target: PathBuf,
    expected_identity: Option<crate::io::atomic_fs::FileIdentity>,
    saw_recycle_flag: std::sync::atomic::AtomicBool,
    aborted: std::sync::atomic::AtomicBool,
}

impl RecycleSink {
    fn abort(&self) -> windows::core::Result<()> {
        self.aborted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Err(ERROR_CANCELLED.to_hresult().into())
    }
}

impl IFileOperationProgressSink_Impl for RecycleSink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hrresult: windows::core::HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        self.abort()
    }
    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _hrrename: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        self.abort()
    }
    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _hrmove: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        self.abort()
    }
    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _hrcopy: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        if dwflags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            crate::io::diag::note(&format!(
                "refusing to delete {} permanently: the shell did not offer recycling (TSF_DELETE_RECYCLE_IF_POSSIBLE absent); keeping the file",
                self.target.display()
            ));
            return self.abort();
        }
        if let Some(expected) = self.expected_identity
            && crate::io::atomic_fs::path_identity_no_reparse(&self.target) != Some(expected)
        {
            crate::io::diag::note(&format!(
                "refusing to recycle {}: the file changed identity before the delete; keeping it",
                self.target.display()
            ));
            return self.abort();
        }
        self.saw_recycle_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<'_, IShellItem>,
        _hrdelete: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        self.abort()
    }
    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows::core::Ref<'_, IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _psztemplatename: &windows::core::PCWSTR,
        _dwfileattributes: u32,
        _hrnew: windows::core::HRESULT,
        _psinewitem: windows::core::Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Moves `target` to the Windows Recycle Bin via `IFileOperation`, or
/// fails without deleting anything. Scope is fail-closed: the target must
/// exist and be a regular file (a directory is never recycled through
/// this path), no path component may be a non-cloud reparse point, and
/// the progress sink aborts when the shell would delete permanently
/// instead of recycling. A missing target is an error, not a silent
/// success — callers that treat "already gone" as done check first.
pub fn recycle_file(target: &Path) -> Result<(), ShellError> {
    recycle_file_with_identity(target, None)
}

/// [`recycle_file`] with the file identity the caller captured when it
/// decided this exact file should go: a swap before (or during) the
/// shell operation aborts instead of recycling the replacement.
pub fn recycle_file_with_identity(
    target: &Path,
    expected_identity: Option<crate::io::atomic_fs::FileIdentity>,
) -> Result<(), ShellError> {
    let meta = target.symlink_metadata().map_err(|err| {
        ShellError::OpenFolder(format!(
            "refusing to recycle {}: cannot inspect it ({err})",
            target.display()
        ))
    })?;
    // Cloud/WOF placeholders report as reparse points whose file type is
    // still a file; directories and devices never pass.
    if meta.is_dir() || (!meta.is_file() && !meta.file_type().is_symlink()) {
        return Err(ShellError::OpenFolder(format!(
            "refusing to recycle {}: not a regular file",
            target.display()
        )));
    }
    if let Some(component) = reparse_component(target) {
        crate::io::diag::note(&format!(
            "refusing to recycle {}: path component {} is a symlink or reparse point; keeping the file",
            target.display(),
            component.display()
        ));
        return Err(ShellError::OpenFolder(format!(
            "refusing to recycle {}: path component {} is a symlink or reparse point",
            target.display(),
            component.display()
        )));
    }
    if !meta.is_file() {
        return Err(ShellError::OpenFolder(format!(
            "refusing to recycle {}: not a regular file",
            target.display()
        )));
    }
    if let Some(expected) = expected_identity
        && crate::io::atomic_fs::path_identity_no_reparse(target) != Some(expected)
    {
        return Err(ShellError::OpenFolder(format!(
            "refusing to recycle {}: the file changed identity; keeping it",
            target.display()
        )));
    }
    let _com = ComStaGuard::init()?;
    let wide = encode_double_nul_utf16(&shell_path(target));
    let sink: IFileOperationProgressSink = RecycleSink {
        target: target.to_path_buf(),
        expected_identity,
        saw_recycle_flag: std::sync::atomic::AtomicBool::new(false),
        aborted: std::sync::atomic::AtomicBool::new(false),
    }
    .into();
    // SAFETY: Runs on the initialized COM STA thread above. `wide` stays
    // alive until `SHCreateItemFromParsingName` has copied/parsed it and
    // ends with two NUL UTF-16 code units. `operation`, `item` and `sink`
    // are owned COM references released on drop, including on error paths.
    unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        operation.SetOperationFlags(FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD | FOF_NO_UI)?;
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>)?;
        operation.DeleteItem(&item, Some(&sink))?;
        operation.PerformOperations()?;
        if operation.GetAnyOperationsAborted()?.as_bool() {
            return Err(ShellError::OpenFolder(
                "IFileOperation recycle was aborted; the file was kept".to_string(),
            ));
        }
    }
    // Honest outcome: success means the file is actually gone from its
    // path. A shell that reported success but left it in place (or never
    // offered the recycle flag) is an error the caller must surface.
    if target.symlink_metadata().is_ok() {
        return Err(ShellError::OpenFolder(format!(
            "recycle of {} reported success but the file is still there; keeping it",
            target.display()
        )));
    }
    Ok(())
}

/// Strips the verbatim \\?\ prefix (mapping \\?\UNC\ back to \\) for shell
/// verbs: ShellExecuteW, ParseDisplayName and SHCreateItemFromParsingName
/// reject verbatim paths even though the download engine accepts them
/// (AR-018 remainder). Long paths lose their prefix here and rely on the
/// shell's own handling, which is the best the shell APIs can do.
fn shell_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    // Long paths keep the verbatim prefix: stripping it would hand the
    // shell a >MAX_PATH name it rejects outright, while the verbatim form
    // at least reaches the filesystem through long-path-aware shell code.
    // Short paths strip it because several shell verbs reject `\\?\`.
    let stripped = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        Some(format!(r"\\{rest}"))
    } else {
        text.strip_prefix(r"\\?\").map(str::to_string)
    };
    match stripped {
        Some(short) if short.encode_utf16().count() <= 240 => PathBuf::from(short),
        _ => path.to_path_buf(),
    }
}

fn open_with_shell(path: &Path) -> Result<(), ShellError> {
    // WHY: `ShellExecuteW` requires COM to be initialized on the calling thread (MSDN); the guard
    // is a no-op refcount bump when the caller already initialized it.
    let _com = ComStaGuard::init()?;
    let cleaned = shell_path(path);
    let target = HSTRING::from(cleaned.as_os_str());
    // SAFETY: `target` is an initialized NUL-terminated `HSTRING` path passed to
    // `ShellExecuteW("open")` on an initialized COM STA thread; return values `<= 32` are errors.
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
    fn shell_path_strips_verbatim_prefixes() {
        assert_eq!(
            shell_path(Path::new(r"\\?\C:\Downloads\file.zip")),
            PathBuf::from(r"C:\Downloads\file.zip")
        );
        assert_eq!(
            shell_path(Path::new(r"\\?\UNC\server\share\file.zip")),
            PathBuf::from(r"\\server\share\file.zip")
        );
        assert_eq!(
            shell_path(Path::new(r"C:\Downloads\file.zip")),
            PathBuf::from(r"C:\Downloads\file.zip")
        );
    }

    #[test]
    fn shell_path_keeps_verbatim_prefix_for_long_paths() {
        let long = format!(r"\\?\C:\Downloads\{}\file.zip", "a".repeat(260));
        assert_eq!(shell_path(Path::new(&long)), PathBuf::from(&long));
        let long_unc = format!(r"\\?\UNC\server\share\{}\file.zip", "a".repeat(260));
        assert_eq!(shell_path(Path::new(&long_unc)), PathBuf::from(&long_unc));
    }

    #[test]
    fn cloud_and_wof_tags_pass_but_link_tags_do_not() {
        assert!(is_cloud_or_wof_tag(0x9000_001A));
        assert!(is_cloud_or_wof_tag(0x9000_F01A));
        assert!(is_cloud_or_wof_tag(0x8000_0017));
        assert!(!is_cloud_or_wof_tag(0xA000_000C)); // symlink
        assert!(!is_cloud_or_wof_tag(0xA000_0003)); // mount point/junction
        assert!(!is_cloud_or_wof_tag(0));
    }

    #[test]
    fn recycle_file_refuses_missing_and_directory_targets() {
        let dir =
            std::env::temp_dir().join(format!("leanget_recycle_scope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert!(recycle_file(&dir.join("missing.bin")).is_err());
        assert!(recycle_file(&dir).is_err(), "a directory is never recycled");
        assert!(dir.is_dir(), "the directory must survive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_execute_failure_reports_the_return_code_not_last_error() {
        let msg = shell_execute_failure(2);
        assert!(
            msg.contains("code 2") && msg.contains("file not found"),
            "{msg}"
        );
        let msg = shell_execute_failure(31);
        assert!(msg.contains("no application associated"), "{msg}");
        assert!(shell_execute_failure(999).contains("unknown error"));
    }

    #[test]
    fn open_url_in_browser_rejects_non_http_schemes_and_double_nul_encodes() {
        assert!(open_url_in_browser("file:///C:/Windows/win.ini").is_err());
        assert!(open_url_in_browser("javascript:alert(1)").is_err());

        let encoded = encode_double_nul_utf16(Path::new(r"C:\Temp\a.zip"));
        assert!(encoded.ends_with(&[0, 0]));
        assert!(encoded.len() > 2);
    }

    #[test]
    fn shell_actions_run_on_a_background_thread() {
        let (tx, rx) = std::sync::mpsc::channel();
        let caller = std::thread::current().id();
        spawn_shell_action("leanget-shell-test", move || {
            let _ = tx.send(std::thread::current().id() != caller);
        });

        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)),
            Ok(true),
            "shell action must not run on the GPUI thread"
        );
    }

    // P2-3: a planted final-component symlink must make recycle_file refuse
    // before SHFileOperationW runs, leaving link and target untouched. The
    // refusal path never initializes COM, so this is testable without shell.
    #[test]
    fn recycle_file_refuses_a_symlink_final_component_and_keeps_both() {
        let dir = std::env::temp_dir().join(format!("leanget_recycle_link_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let victim = dir.join("victim.bin");
        std::fs::write(&victim, b"victim").expect("seed victim");
        let link = dir.join("download.bin");
        std::os::windows::fs::symlink_file(&victim, &link).expect("plant symlink");

        let result = recycle_file(&link);
        assert!(
            result.is_err(),
            "recycle must refuse a reparse target: {result:?}"
        );
        assert_eq!(reparse_component(&link), Some(link.clone()));
        assert!(
            std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            "the symlink itself must survive a refused recycle"
        );
        assert_eq!(
            std::fs::read(&victim).expect("read victim"),
            b"victim",
            "the symlink target must not be recycled"
        );

        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // P2-3: an ancestor symlink (junction-style swap of the containing
    // folder) must likewise refuse, even though the final file is regular.
    #[test]
    fn recycle_file_refuses_a_path_under_a_symlinked_ancestor() {
        let dir =
            std::env::temp_dir().join(format!("leanget_recycle_linkdir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("real");
        std::fs::create_dir_all(&real).expect("mkdir");
        let victim = real.join("download.bin");
        std::fs::write(&victim, b"victim").expect("seed victim");
        let link_dir = dir.join("linkdir");
        std::os::windows::fs::symlink_dir(&real, &link_dir).expect("plant dir symlink");
        let through_link = link_dir.join("download.bin");

        let result = recycle_file(&through_link);
        assert!(
            result.is_err(),
            "recycle must refuse a path under a reparse ancestor: {result:?}"
        );
        assert_eq!(
            std::fs::read(&victim).expect("read victim"),
            b"victim",
            "the file behind the ancestor link must not be recycled"
        );

        let _ = std::fs::remove_dir(&link_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

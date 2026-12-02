//! UI-facing shell helpers. Every function in this module is safe to call from a GPUI event
//! handler unless its name ends in `_blocking`; those two are only for code that already runs on
//! a dedicated background thread.

use std::path::{Path, PathBuf};

use crate::io::win32_shell;

/// Opens a file with its default Windows application without blocking the GPUI thread.
pub fn open_file(target: PathBuf) {
    win32_shell::open_file_async(target);
}

/// Opens a folder in Explorer without blocking the GPUI thread.
pub fn open_folder(target: PathBuf) {
    win32_shell::open_folder_in_explorer_async(target);
}

/// Reveals a file/folder in Explorer without blocking the GPUI thread.
pub fn reveal(target: PathBuf) {
    win32_shell::reveal_in_explorer_async(target);
}

/// Opens an HTTP(S) URL in the default browser without blocking the GPUI thread.
pub fn open_url(url: String) {
    win32_shell::open_url_in_browser_async(url);
}

/// Runs the modal folder picker. **Must only be called from a dedicated background thread.**
pub fn pick_folder_blocking(owner: Option<isize>) -> Result<Option<PathBuf>, String> {
    win32_shell::pick_folder(owner).map_err(|err| err.to_string())
}

/// Opens a folder synchronously. **Must only be called from a background worker**, for example
/// when a shell sequence must finish before the next window is launched.
pub fn open_folder_blocking(dir: &Path) -> Result<(), String> {
    win32_shell::open_folder_in_explorer(dir).map_err(|err| err.to_string())
}

/// Opens a file synchronously. **Must only be called from a background worker**, for example a
/// thread that just wrote the file and now wants to show it.
pub fn open_file_blocking(target: &Path) -> Result<(), String> {
    win32_shell::open_file(target).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn collect_ui_sources(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_ui_sources(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn only_this_module_may_reference_the_win32_shell() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("ui");
        let mut sources = Vec::new();
        collect_ui_sources(&root, &mut sources);
        assert!(!sources.is_empty(), "UI source scan found no files");

        for path in sources {
            if path.file_name().is_some_and(|name| name == "shell.rs") {
                continue;
            }
            let source = fs::read_to_string(&path).expect("read UI source");
            for forbidden in [
                "win32_shell::",
                "ShellExecuteW",
                "SHOpenFolderAndSelectItems",
                "SHFileOperationW",
            ] {
                assert!(
                    !source.contains(forbidden),
                    "{} must use crate::ui::shell instead of {forbidden}",
                    path.display()
                );
            }
        }
    }
}

//! Windows long-path (`MAX_PATH` = 260) probe and surfacing (LG-R13-013 / R14).
//!
//! Read-only probe of
//! `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled`
//! (`REG_DWORD`, missing = disabled) plus the pure UTF-16 length check used to
//! warn when a final target path exceeds 260 units while long paths are
//! disabled. This slice only *surfaces* the risk via [`crate::io::diag::note`];
//! it does not shorten paths or change success/failure semantics (that is an
//! R15+ design decision).

use std::path::Path;
use std::sync::OnceLock;

/// Classic Win32 `MAX_PATH` limit, counted in UTF-16 code units.
pub const LONG_PATH_LIMIT_UNITS: usize = 260;

/// Pure DWORD interpretation: only a present non-zero value enables long paths;
/// a missing value (`None`) or `0` means disabled.
fn long_paths_enabled_from_dword(value: Option<u32>) -> bool {
    matches!(value, Some(v) if v != 0)
}

/// Counts `path` in UTF-16 code units, the same unit the archive target cap
/// uses (`src/core/archive.rs`: `to_string_lossy().encode_utf16().count()`),
/// separators included.
pub fn path_utf16_len(path: &Path) -> usize {
    path.to_string_lossy().encode_utf16().count()
}

/// Returns the UTF-16 length to warn about when `path` is over the limit and
/// long paths are disabled; `None` otherwise.
fn overlong_len(path: &Path, long_paths_enabled: bool) -> Option<usize> {
    if long_paths_enabled {
        return None;
    }
    let len = path_utf16_len(path);
    (len > LONG_PATH_LIMIT_UNITS).then_some(len)
}

/// Pure row-warning predicate (LG-R15-009): `path` is over the 260-unit
/// limit while long paths are disabled. Factored out of the row renderer so
/// the condition is unit-testable without GPUI; no outcome changes.
pub fn overlong_row_warning(path: &Path, long_paths_enabled: bool) -> bool {
    overlong_len(path, long_paths_enabled).is_some()
}

/// Notes a warning (naming the length) when `path` exceeds 260 UTF-16 units
/// and long paths are disabled. Diagnostics are best-effort and never change
/// the behaviour they observe.
pub fn note_if_overlong_path(path: &Path) {
    if let Some(len) = overlong_len(path, long_paths_enabled()) {
        crate::io::diag::note(&format!(
            "WARNING: target path is {len} UTF-16 units (> {LONG_PATH_LIMIT_UNITS}) but Windows \
             long paths are disabled (LongPathsEnabled missing/0); it may fail to open: {}",
            path.display()
        ));
    }
}

/// Whether Windows long paths are enabled on every process via
/// `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled`.
/// A missing value, `0`, or any read failure means disabled; non-Windows
/// builds always report `false`.
/// Cached probe (LG-R15-009): the registry value cannot change for this
/// process's lifetime in any way the UI acts on, so row rendering must not
/// re-read the registry per row per frame. First call probes, later calls
/// return the cached answer.
pub fn long_paths_enabled() -> bool {
    // LG-R15-004: the registry value is a process-global policy that cannot
    // change for a running process in practice; cache the probe so per-intake
    // overlong-path checks do not re-read the registry on every download.
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(read_long_paths_enabled_from_registry)
}

#[cfg(windows)]
fn read_long_paths_enabled_from_registry() -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;

    let mut value: u32 = 0;
    let mut size_bytes: u32 = u32::try_from(std::mem::size_of::<u32>()).unwrap_or(u32::MAX);
    // SAFETY: `w!(...)` yields static NUL-terminated UTF-16 literals; `value` and
    // `size_bytes` are valid stack locals sized for `REG_DWORD` (4 bytes).
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SYSTEM\CurrentControlSet\Control\FileSystem"),
            w!("LongPathsEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size_bytes),
        )
    };
    long_paths_enabled_from_dword((status == ERROR_SUCCESS).then_some(value))
}

/// Non-Windows builds have no such registry policy; long paths are disabled.
#[cfg(not(windows))]
fn read_long_paths_enabled_from_registry() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn dword_parse_missing_and_zero_are_disabled_nonzero_enabled() {
        assert!(!long_paths_enabled_from_dword(None));
        assert!(!long_paths_enabled_from_dword(Some(0)));
        assert!(long_paths_enabled_from_dword(Some(1)));
        assert!(long_paths_enabled_from_dword(Some(2)));
    }

    #[test]
    fn path_utf16_len_counts_units_not_bytes_or_chars() {
        // ASCII: 1 unit/char. Astral char: 2 UTF-16 units but 1 char / 4 bytes.
        assert_eq!(path_utf16_len(Path::new("abc")), 3);
        assert_eq!(path_utf16_len(Path::new("\u{1F600}")), 2);
        let long = PathBuf::from(format!("C:\\{}", "a".repeat(260)));
        assert_eq!(path_utf16_len(&long), 3 + 260);
    }

    #[test]
    fn overlong_only_when_disabled_and_over_260() {
        let at_limit = PathBuf::from("a".repeat(LONG_PATH_LIMIT_UNITS));
        let over = PathBuf::from("a".repeat(LONG_PATH_LIMIT_UNITS + 1));
        let over_astral = PathBuf::from("\u{1F600}".repeat(131)); // 262 units

        assert_eq!(overlong_len(&at_limit, false), None);
        assert_eq!(overlong_len(&over, false), Some(LONG_PATH_LIMIT_UNITS + 1));
        assert_eq!(overlong_len(&over_astral, false), Some(262));
        assert_eq!(overlong_len(&over, true), None);
        assert_eq!(overlong_len(Path::new("short"), false), None);
    }

    #[test]
    fn overlong_row_warning_only_when_disabled_and_over_260() {
        // LG-R15-009: the download-row chip condition, factored pure.
        let at_limit = PathBuf::from("a".repeat(LONG_PATH_LIMIT_UNITS));
        let over = PathBuf::from("a".repeat(LONG_PATH_LIMIT_UNITS + 1));
        assert!(overlong_row_warning(&over, false));
        assert!(!overlong_row_warning(&over, true));
        assert!(!overlong_row_warning(&at_limit, false));
        assert!(!overlong_row_warning(Path::new("short"), false));
    }

    #[test]
    fn non_windows_probe_is_disabled() {
        // Windows registry runtime is PC-GAP (see slice report); the pure
        // parsers above cover the logic. Only assert the off-Windows stub.
        #[cfg(not(windows))]
        assert!(!long_paths_enabled());
    }
}

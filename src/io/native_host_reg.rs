use std::path::{Path, PathBuf};

use serde::Serialize;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{HSTRING, PCWSTR};

use crate::config::app_data_dir;
use crate::io::atomic_fs::{self, FsError};

pub const NATIVE_HOST_NAME: &str = "dev.rolarocka.leanget";
/// Derived from the pinned RSA public key in `extension/manifest.json`.
pub const DEFAULT_EXTENSION_ID: &str = "dkkgnfiiopeaacamdenhhjpgglpgohfc";
/// Flip to `true` once the extension is published on the Chrome Web Store.
pub const STORE_PUBLISHED: bool = false;
const CHROME_UPDATE_URL: &str = "https://clients2.google.com/service/update2/crx";
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "LeanGet";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromiumBrowser {
    Chrome,
    Brave,
    Edge,
}

impl ChromiumBrowser {
    pub const ALL: [Self; 3] = [Self::Chrome, Self::Edge, Self::Brave];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome",
            Self::Edge => "Edge",
            Self::Brave => "Brave",
        }
    }

    pub fn extensions_url(self) -> &'static str {
        match self {
            Self::Chrome => "chrome://extensions",
            Self::Edge => "edge://extensions",
            Self::Brave => "brave://extensions",
        }
    }

    fn exe_name(self) -> &'static str {
        match self {
            Self::Chrome => "chrome.exe",
            Self::Edge => "msedge.exe",
            Self::Brave => "brave.exe",
        }
    }

    /// The installed browser executable, read from the `App Paths` registry key that the Windows
    /// Run dialog uses. `None` when the browser is not installed (or its entry is stale).
    pub fn installed_exe(self) -> Option<PathBuf> {
        let subkey = format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{}",
            self.exe_name()
        );
        [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER]
            .into_iter()
            .find_map(|root| match read_default_sz(root, &subkey) {
                PreviousKeyState::Value(value) => {
                    let path = PathBuf::from(value.trim().trim_matches('"'));
                    path.is_file().then_some(path)
                }
                _ => None,
            })
    }

    /// Brings up a fresh window of this browser so the user can paste `extensions_url()`.
    ///
    /// The extensions page itself cannot be opened for the user: Chrome and Edge ignore a
    /// `chrome://` / `edge://` URL passed on the command line (verified with current builds, in a
    /// clean profile), and the default-browser shell verb only accepts http(s). A new window opens
    /// on the new-tab page with the address bar focused, ready for Ctrl+V.
    pub fn open_new_window(self) -> Result<(), RegError> {
        let exe = self
            .installed_exe()
            .ok_or(RegError::BrowserNotInstalled(self.display_name()))?;
        std::process::Command::new(&exe)
            .arg("--new-window")
            .spawn()
            .map(drop)
            .map_err(|err| RegError::BrowserLaunch(format!("{}: {err}", self.display_name())))
    }

    pub fn external_extension_subkey(self, extension_id: &str) -> String {
        let base = match self {
            Self::Chrome => r"Software\Google\Chrome\Extensions",
            Self::Brave => r"Software\BraveSoftware\Brave-Browser\Extensions",
            Self::Edge => r"Software\Microsoft\Edge\Extensions",
        };
        format!(r"{base}\{extension_id}")
    }
}

/// Registers the external-extension `update_url` in HKCU so the browser prompts to enable it on
/// next launch. Only active when `STORE_PUBLISHED` is `true`; returns `Ok(false)` otherwise.
pub fn offer_extension(browser: ChromiumBrowser, extension_id: &str) -> Result<bool, RegError> {
    let trimmed = extension_id.trim();
    if !validate_extension_id(trimmed) {
        return Err(RegError::InvalidExtensionId);
    }
    if !STORE_PUBLISHED {
        return Ok(false);
    }
    let subkey = browser.external_extension_subkey(trimmed);
    write_hkcu_named_sz(&subkey, Some("update_url"), CHROME_UPDATE_URL)?;
    Ok(true)
}

const BROWSER_KEY_PATHS: [&str; 3] = [
    r"Software\Google\Chrome\NativeMessagingHosts\dev.rolarocka.leanget",
    r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\dev.rolarocka.leanget",
    r"Software\Microsoft\Edge\NativeMessagingHosts\dev.rolarocka.leanget",
];

#[derive(Debug, thiserror::Error)]
pub enum RegError {
    #[error("invalid Chromium extension ID (expected 32 lowercase letters a-p)")]
    InvalidExtensionId,
    #[error("filesystem error: {0}")]
    Fs(#[from] FsError),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("registry error (Win32 code {0})")]
    Registry(u32),
    #[error("native host executable not found: {}", .0.display())]
    HostExeMissing(PathBuf),
    #[error("{0} is not installed (no App Paths entry found)")]
    BrowserNotInstalled(&'static str),
    #[error("could not start {0}")]
    BrowserLaunch(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationStatus {
    pub manifest_path: PathBuf,
    pub manifest_exists: bool,
    pub host_exe_exists: bool,
    pub chrome_registered: bool,
    pub brave_registered: bool,
    pub edge_registered: bool,
}

impl RegistrationStatus {
    pub fn any_registered(&self) -> bool {
        self.manifest_exists
            && self.host_exe_exists
            && (self.chrome_registered || self.brave_registered || self.edge_registered)
    }
}

#[derive(Serialize)]
struct NativeHostManifest<'a> {
    name: &'a str,
    description: &'a str,
    path: String,
    #[serde(rename = "type")]
    host_type: &'a str,
    allowed_origins: [String; 1],
}

/// Validates a Chromium unpacked/store extension ID (32 characters in `a..=p`).
pub fn validate_extension_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.len() == 32 && trimmed.bytes().all(|b| matches!(b, b'a'..=b'p'))
}

pub fn host_manifest_path() -> PathBuf {
    app_data_dir().join("leanget-host.json")
}

pub fn build_manifest_json(extension_id: &str, host_exe_path: &Path) -> Result<Vec<u8>, RegError> {
    let trimmed = extension_id.trim();
    if !validate_extension_id(trimmed) {
        return Err(RegError::InvalidExtensionId);
    }

    let manifest = NativeHostManifest {
        name: NATIVE_HOST_NAME,
        description: "LeanGet Native Messaging Host",
        path: host_exe_path.to_string_lossy().into_owned(),
        host_type: "stdio",
        allowed_origins: [format!("chrome-extension://{trimmed}/")],
    };
    Ok(serde_json::to_vec_pretty(&manifest)?)
}

/// Writes `%APPDATA%\LeanGet\leanget-host.json` and registers it under `HKCU`
/// for Chrome, Brave, and Edge without requiring admin/UAC.
///
/// All-or-nothing: the host executable must exist, and if any registry key fails to write, the
/// keys written so far and the manifest file are restored to their previous state.
pub fn register_native_host(extension_id: &str, host_exe_path: &Path) -> Result<PathBuf, RegError> {
    let json_bytes = build_manifest_json(extension_id, host_exe_path)?;
    ensure_host_exe_exists(host_exe_path)?;

    let manifest_path = host_manifest_path();
    let previous_manifest = std::fs::read(&manifest_path).ok();
    atomic_fs::write_atomic(&manifest_path, &json_bytes)?;

    let manifest_str = manifest_path.to_string_lossy().into_owned();
    let registered = apply_all_or_rollback(
        &BROWSER_KEY_PATHS,
        read_hkcu_default_sz,
        |subkey| write_hkcu_default_sz(subkey, &manifest_str),
        |subkey, previous| match previous {
            PreviousKeyState::Value(value) => {
                let _ = write_hkcu_default_sz(subkey, &value);
            }
            PreviousKeyState::NotFound => delete_hkcu_key(subkey),
            PreviousKeyState::Unreadable => {}
        },
    );

    if let Err(err) = registered {
        match previous_manifest {
            Some(bytes) => {
                let _ = atomic_fs::write_atomic(&manifest_path, &bytes);
            }
            None => {
                let _ = std::fs::remove_file(&manifest_path);
            }
        }
        return Err(err);
    }

    Ok(manifest_path)
}

fn ensure_host_exe_exists(host_exe_path: &Path) -> Result<(), RegError> {
    if host_exe_path.is_file() {
        Ok(())
    } else {
        Err(RegError::HostExeMissing(host_exe_path.to_path_buf()))
    }
}

/// Applies `apply` to every key in order. On the first failure, every key attempted so far
/// (including the failing one, which may be half-written) is handed to `restore` in reverse
/// order together with the value `snapshot` captured before it was touched.
fn apply_all_or_rollback<K: Copy, P>(
    keys: &[K],
    snapshot: impl Fn(K) -> P,
    apply: impl Fn(K) -> Result<(), RegError>,
    restore: impl Fn(K, P),
) -> Result<(), RegError> {
    let mut attempted: Vec<(K, P)> = Vec::with_capacity(keys.len());
    for &key in keys {
        attempted.push((key, snapshot(key)));
        if let Err(err) = apply(key) {
            for (key, previous) in attempted.into_iter().rev() {
                restore(key, previous);
            }
            return Err(err);
        }
    }
    Ok(())
}

pub fn registration_status(host_exe_path: &Path) -> RegistrationStatus {
    let manifest_path = host_manifest_path();
    let expected = manifest_path.to_string_lossy();
    RegistrationStatus {
        manifest_exists: manifest_path.exists(),
        host_exe_exists: host_exe_path.exists(),
        chrome_registered: matches!(
            read_hkcu_default_sz(BROWSER_KEY_PATHS[0]),
            PreviousKeyState::Value(v) if v.eq_ignore_ascii_case(&expected)
        ),
        brave_registered: matches!(
            read_hkcu_default_sz(BROWSER_KEY_PATHS[1]),
            PreviousKeyState::Value(v) if v.eq_ignore_ascii_case(&expected)
        ),
        edge_registered: matches!(
            read_hkcu_default_sz(BROWSER_KEY_PATHS[2]),
            PreviousKeyState::Value(v) if v.eq_ignore_ascii_case(&expected)
        ),
        manifest_path,
    }
}

pub fn format_autostart_command(exe_path: &Path, start_minimized: bool) -> String {
    let exe = exe_path.to_string_lossy();
    if start_minimized {
        format!("\"{exe}\" --tray")
    } else {
        format!("\"{exe}\"")
    }
}

/// Enables or disables Windows login autostart under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
/// without requiring admin/UAC.
pub fn set_autostart(enabled: bool, exe_path: &Path, start_minimized: bool) -> Result<(), RegError> {
    if enabled {
        let cmd = format_autostart_command(exe_path, start_minimized);
        write_hkcu_named_sz(RUN_SUBKEY, Some(RUN_VALUE_NAME), &cmd)
    } else {
        delete_hkcu_value(RUN_SUBKEY, RUN_VALUE_NAME)
    }
}

fn write_hkcu_default_sz(subkey: &str, value: &str) -> Result<(), RegError> {
    write_hkcu_named_sz(subkey, None, value)
}

fn write_hkcu_named_sz(
    subkey: &str,
    value_name: Option<&str>,
    value: &str,
) -> Result<(), RegError> {
    let wide_subkey = HSTRING::from(subkey);
    let mut hkey = Default::default();

    // SAFETY: `wide_subkey` is null-terminated UTF-16 and `hkey` is a valid stack out-pointer.
    let create_status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &wide_subkey,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if create_status != ERROR_SUCCESS {
        return Err(RegError::Registry(create_status.0));
    }

    let mut utf16: Vec<u16> = value.encode_utf16().collect();
    utf16.push(0);
    // SAFETY: `utf16` is a valid null-terminated UTF-16 slice; byte length is `utf16.len() * 2`.
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(utf16.as_ptr().cast::<u8>(), utf16.len() * 2) };

    let wide_name = value_name.map(HSTRING::from);
    let name_pcwstr = wide_name
        .as_ref()
        .map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr()));

    // SAFETY: `hkey` is an open registry key from `RegCreateKeyExW`.
    let set_status = unsafe { RegSetValueExW(hkey, name_pcwstr, None, REG_SZ, Some(bytes)) };
    // SAFETY: `hkey` must be closed regardless of `RegSetValueExW` outcome.
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if set_status != ERROR_SUCCESS {
        return Err(RegError::Registry(set_status.0));
    }
    Ok(())
}

/// Best-effort removal of a key this module created (used only for rollback).
fn delete_hkcu_key(subkey: &str) {
    let wide_subkey = HSTRING::from(subkey);
    // SAFETY: `wide_subkey` is a null-terminated UTF-16 key path; the key has no subkeys.
    unsafe {
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &wide_subkey);
    }
}

fn delete_hkcu_value(subkey: &str, value_name: &str) -> Result<(), RegError> {
    let wide_subkey = HSTRING::from(subkey);
    let mut hkey = Default::default();

    // SAFETY: Opens `HKCU\subkey` with write access if it exists.
    let open_status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &wide_subkey,
            None,
            KEY_WRITE,
            &mut hkey,
        )
    };
    if open_status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if open_status != ERROR_SUCCESS {
        return Err(RegError::Registry(open_status.0));
    }

    let wide_name = HSTRING::from(value_name);
    // SAFETY: `hkey` is an open key and `wide_name` is a null-terminated UTF-16 value name.
    let del_status = unsafe { RegDeleteValueW(hkey, &wide_name) };
    // SAFETY: `hkey` must be closed regardless of `RegDeleteValueW` outcome.
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if del_status == ERROR_SUCCESS || del_status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(RegError::Registry(del_status.0))
    }
}

enum PreviousKeyState {
    NotFound,
    Value(String),
    Unreadable,
}

fn read_hkcu_default_sz(subkey: &str) -> PreviousKeyState {
    read_default_sz(HKEY_CURRENT_USER, subkey)
}

fn read_default_sz(root: HKEY, subkey: &str) -> PreviousKeyState {
    let wide_subkey = HSTRING::from(subkey);
    let mut bytes_len: u32 = 0;

    // SAFETY: Query required buffer size in bytes for the `(Default)` `REG_SZ` value.
    let status = unsafe {
        RegGetValueW(
            root,
            &wide_subkey,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes_len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return PreviousKeyState::NotFound;
    }
    if status != ERROR_SUCCESS {
        return PreviousKeyState::Unreadable;
    }
    if bytes_len < 2 {
        return PreviousKeyState::Value(String::new());
    }

    let mut buf = vec![0u16; (bytes_len as usize).div_ceil(2)];
    let mut actual_bytes = bytes_len;
    // SAFETY: `buf` is sized to hold at least `bytes_len` bytes of UTF-16 data.
    let status = unsafe {
        RegGetValueW(
            root,
            &wide_subkey,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut actual_bytes),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return PreviousKeyState::NotFound;
    }
    if status != ERROR_SUCCESS {
        return PreviousKeyState::Unreadable;
    }

    let len_u16 = (actual_bytes as usize / 2).min(buf.len());
    let slice = &buf[..len_u16];
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    PreviousKeyState::Value(String::from_utf16_lossy(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_chromium_extension_ids() {
        assert!(validate_extension_id(DEFAULT_EXTENSION_ID));
        assert!(validate_extension_id("abcdefghijklmnopabcdefghijklmnop"));
        assert!(!validate_extension_id("short"));
        assert!(!validate_extension_id("ABCDEFGHIJKLMNOPABCDEFGHIJKLMNOP"));
        assert!(!validate_extension_id("abcdefghijklmnopabcdefghijklmnoq"));
    }

    #[test]
    fn each_browser_resolves_its_own_executable_and_extensions_page() {
        let expected = [
            (ChromiumBrowser::Chrome, "chrome.exe", "chrome://extensions"),
            (ChromiumBrowser::Edge, "msedge.exe", "edge://extensions"),
            (ChromiumBrowser::Brave, "brave.exe", "brave://extensions"),
        ];
        for (browser, exe, url) in expected {
            assert_eq!(browser.exe_name(), exe);
            assert_eq!(browser.extensions_url(), url);
            // Whatever is installed on the machine, a returned path must be a real file.
            if let Some(path) = browser.installed_exe() {
                assert!(path.is_file(), "{browser:?}: {}", path.display());
            }
        }
    }

    #[test]
    fn offer_extension_respects_store_gate_and_validates_id() {
        assert!(offer_extension(ChromiumBrowser::Chrome, "bad").is_err());
        assert_eq!(
            offer_extension(ChromiumBrowser::Chrome, DEFAULT_EXTENSION_ID).unwrap(),
            STORE_PUBLISHED
        );
        assert_eq!(
            ChromiumBrowser::Edge.external_extension_subkey(DEFAULT_EXTENSION_ID),
            format!(r"Software\Microsoft\Edge\Extensions\{DEFAULT_EXTENSION_ID}")
        );
    }

    #[test]
    fn builds_valid_native_host_manifest_json() {
        let json = build_manifest_json(
            "abcdefghijklmnopabcdefghijklmnop",
            Path::new(r"C:\Apps\LeanGet\leanget-host.exe"),
        )
        .expect("build manifest");
        let parsed: serde_json::Value = serde_json::from_slice(&json).expect("parse json");
        assert_eq!(parsed["name"], NATIVE_HOST_NAME);
        assert_eq!(parsed["type"], "stdio");
        assert_eq!(
            parsed["allowed_origins"][0],
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/"
        );
    }

    #[test]
    fn rejects_missing_host_exe_and_accepts_existing_file() {
        let missing = Path::new(r"C:\definitely\not\here\leanget-host.exe");
        assert!(matches!(
            ensure_host_exe_exists(missing),
            Err(RegError::HostExeMissing(_))
        ));
        let existing = std::env::current_exe().expect("current exe");
        assert!(ensure_host_exe_exists(&existing).is_ok());
    }

    #[test]
    fn partial_registration_is_rolled_back_in_reverse_order() {
        use std::cell::RefCell;
        let restored: RefCell<Vec<(&str, Option<String>)>> = RefCell::new(Vec::new());
        let applied: RefCell<Vec<&str>> = RefCell::new(Vec::new());

        let result = apply_all_or_rollback(
            &["chrome", "brave", "edge"],
            |k| (k == "brave").then(|| "old-brave".to_string()),
            |k| {
                if k == "edge" {
                    return Err(RegError::Registry(5));
                }
                applied.borrow_mut().push(k);
                Ok(())
            },
            |k, prev| restored.borrow_mut().push((k, prev)),
        );

        assert!(matches!(result, Err(RegError::Registry(5))));
        assert_eq!(*applied.borrow(), vec!["chrome", "brave"]);
        assert_eq!(
            *restored.borrow(),
            vec![
                ("edge", None),
                ("brave", Some("old-brave".to_string())),
                ("chrome", None),
            ]
        );
    }

    #[test]
    fn complete_registration_is_not_rolled_back() {
        use std::cell::RefCell;
        let restored: RefCell<usize> = RefCell::new(0);
        let result = apply_all_or_rollback(
            &["a", "b"],
            |_| None::<String>,
            |_| Ok(()),
            |_, _| *restored.borrow_mut() += 1,
        );
        assert!(result.is_ok());
        assert_eq!(*restored.borrow(), 0);
    }

    #[test]
    fn formats_autostart_command_with_and_without_tray_flag() {
        let exe = Path::new(r"C:\Apps\LeanGet\leanget.exe");
        assert_eq!(
            format_autostart_command(exe, false),
            r#""C:\Apps\LeanGet\leanget.exe""#
        );
        assert_eq!(
            format_autostart_command(exe, true),
            r#""C:\Apps\LeanGet\leanget.exe" --tray"#
        );
    }
}

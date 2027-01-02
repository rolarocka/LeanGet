use std::path::{Path, PathBuf};

use serde::Serialize;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{HSTRING, PCWSTR};

use crate::config::app_data_dir;
use crate::io::atomic_fs::{self, FsError};

pub const NATIVE_HOST_NAME: &str = "dev.rolarocka.leanget";
/// Derived from the pinned RSA public key in `extension/manifest.json`.
pub const DEFAULT_EXTENSION_ID: &str = "dkkgnfiiopeaacamdenhhjpgglpgohfc";
/// Chrome Web Store ID of the published extension (also used by Brave). `None` until the listing
/// is live; set it then, and the browser offer plus the extra allowed origin switch on by themselves.
pub const CHROME_STORE_EXTENSION_ID: Option<&str> = None;
/// Microsoft Edge Add-ons ID. Edge Add-ons always assigns its own ID, so it differs from the
/// Chrome Web Store ID and from `DEFAULT_EXTENSION_ID`. `None` until the listing is live.
pub const EDGE_STORE_EXTENSION_ID: Option<&str> = None;
const CHROME_UPDATE_URL: &str = "https://clients2.google.com/service/update2/crx";
const EDGE_UPDATE_URL: &str = "https://edge.microsoft.com/extensionwebstorebase/v1/crx";
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "LeanGet";
/// A native-host manifest path is a few hundred bytes. A `REG_SZ` longer than this is garbage
/// (or a hostile registry value) and is not worth allocating for.
const MAX_DEFAULT_SZ_BYTES: u32 = 16 * 1024;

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
        let read = |root: HKEY, require_program_files: bool| match read_default_sz(root, &subkey) {
            KeyState::Value(value) => {
                let path = PathBuf::from(value.trim().trim_matches('"'));
                if !path.is_file() {
                    return None;
                }
                // RB-10: an HKCU App Paths entry is user-writable; only trust it when it
                // points into Program Files, never at an arbitrary same-user executable.
                if require_program_files && !is_under_program_files(&path) {
                    return None;
                }
                Some(path)
            }
            _ => None,
        };
        read(HKEY_LOCAL_MACHINE, false).or_else(|| read(HKEY_CURRENT_USER, true))
    }

    /// Brings up a fresh window of this browser so the user can paste `extensions_url()`.
    ///
    /// The extensions page itself cannot be opened for the user: Chrome and Edge ignore a
    /// `chrome://` / `edge://` URL passed on the command line (verified with current builds, in a
    /// clean profile), and the default-browser shell verb only accepts http(s). A new window opens
    /// on the new-tab page with the address bar focused, ready for Ctrl+V.
    pub fn open_new_window(self) -> Result<(), RegError> {
        #[cfg(feature = "chaos-hook")]
        if crate::chaos_hook::block_tabu("browser-open-new-window") {
            return Ok(());
        }
        let exe = self
            .installed_exe()
            .ok_or(RegError::BrowserNotInstalled(self.display_name()))?;
        std::process::Command::new(&exe)
            .arg("--new-window")
            .spawn()
            .map(drop)
            .map_err(|err| RegError::BrowserLaunch(format!("{}: {err}", self.display_name())))
    }

    /// Store ID of the published extension for this browser, if it is listed in its store.
    pub fn store_extension_id(self) -> Option<&'static str> {
        match self {
            Self::Chrome | Self::Brave => CHROME_STORE_EXTENSION_ID,
            Self::Edge => EDGE_STORE_EXTENSION_ID,
        }
    }

    fn store_update_url(self) -> &'static str {
        match self {
            Self::Chrome | Self::Brave => CHROME_UPDATE_URL,
            Self::Edge => EDGE_UPDATE_URL,
        }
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

/// True when `path` resolves inside one of the given installation roots (canonicalized so a
/// symlink/junction or `..` cannot escape the root). Used for the HKCU `App Paths` trust rule.
fn is_under_any_root(path: &Path, roots: &[PathBuf]) -> bool {
    let Ok(path) = std::fs::canonicalize(path) else {
        return false;
    };
    roots
        .iter()
        .any(|root| std::fs::canonicalize(root).is_ok_and(|root| path.starts_with(&root)))
}

fn is_under_program_files(path: &Path) -> bool {
    let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    is_under_any_root(path, &roots)
}

/// Registers the store extension's external-extension `update_url` in HKCU so the browser prompts
/// to enable it on next launch. Returns `Ok(false)` while the browser has no store listing
/// (`ChromiumBrowser::store_extension_id`), so the caller falls back to the manual install.
pub fn offer_extension(browser: ChromiumBrowser) -> Result<bool, RegError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("offer-extension") {
        let _ = browser;
        return Ok(false);
    }
    let Some(store_id) = browser.store_extension_id() else {
        return Ok(false);
    };
    if !validate_extension_id(store_id) {
        return Err(RegError::InvalidExtensionId);
    }
    let subkey = browser.external_extension_subkey(store_id);
    write_hkcu_named_sz(&subkey, Some("update_url"), browser.store_update_url())?;
    Ok(true)
}

/// External-extension subkeys `offer_extension` may have created `update_url` values under,
/// per browser whose store ID is actually configured (empty while no listing is live, like
/// `offer_extension` itself). Chrome and Brave share a store ID but keep separate subkeys.
fn offered_extension_subkeys() -> Vec<String> {
    ChromiumBrowser::ALL
        .iter()
        .filter_map(|browser| {
            browser
                .store_extension_id()
                .filter(|store_id| validate_extension_id(store_id))
                .map(|store_id| browser.external_extension_subkey(store_id))
        })
        .collect()
}

/// Every extension ID the native host must accept: the pinned unpacked ID, the store IDs that are
/// live, and the user's configured ID (Settings → Browser) when it is valid. Order is stable and
/// duplicates are dropped, so the manifest only changes when the set changes.
pub fn allowed_extension_ids(configured_id: &str) -> Vec<String> {
    let candidates = [
        Some(DEFAULT_EXTENSION_ID),
        CHROME_STORE_EXTENSION_ID,
        EDGE_STORE_EXTENSION_ID,
        Some(configured_id.trim()),
    ];
    let mut ids: Vec<String> = Vec::with_capacity(candidates.len());
    for id in candidates.into_iter().flatten() {
        if validate_extension_id(id) && !ids.iter().any(|known| known == id) {
            ids.push(id.to_string());
        }
    }
    ids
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
    allowed_origins: Vec<String>,
}

/// Validates a Chromium unpacked/store extension ID (32 characters in `a..=p`).
pub fn validate_extension_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.len() == 32 && trimmed.bytes().all(|b| matches!(b, b'a'..=b'p'))
}

pub fn host_manifest_path() -> PathBuf {
    app_data_dir().join("leanget-host.json")
}

/// Normalizes a Windows path for comparison: forward slashes, no trailing separator, no `\\?\`
/// verbatim prefix (verbatim UNC maps back to `\\server\share`), lower case (Windows paths are
/// case-insensitive).
fn normalize_host_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('\\', "/");
    while text.ends_with('/') && text.len() > 1 {
        text.pop();
    }
    let lower = text.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("//?/unc/") {
        format!("//{rest}")
    } else {
        lower
            .strip_prefix("//?/")
            .map(str::to_string)
            .unwrap_or(lower)
    }
}

/// True when the manifest exists and its `"path"` points at the executable this build expects.
/// A manifest left over from a moved/old install must not count as registered.
fn manifest_targets_host(manifest_path: &Path, host_exe_path: &Path) -> bool {
    // Bounded read: the manifest is a few hundred bytes; a huge file at this
    // path is tampered/corrupt and must not be loaded whole.
    let Some(bytes) = crate::io::atomic_fs::read_capped(manifest_path, 64 * 1024) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    let Some(path) = value.get("path").and_then(|value| value.as_str()) else {
        return false;
    };
    normalize_host_path(Path::new(path)) == normalize_host_path(host_exe_path)
}

/// Builds the host manifest. `extension_id` is the user's configured ID: it must be valid, and it
/// is allowed next to the pinned and store IDs (`allowed_extension_ids`).
pub fn build_manifest_json(extension_id: &str, host_exe_path: &Path) -> Result<Vec<u8>, RegError> {
    if !validate_extension_id(extension_id) {
        return Err(RegError::InvalidExtensionId);
    }

    let manifest = NativeHostManifest {
        name: NATIVE_HOST_NAME,
        description: "LeanGet Native Messaging Host",
        path: host_exe_path.to_string_lossy().into_owned(),
        host_type: "stdio",
        allowed_origins: allowed_extension_ids(extension_id)
            .into_iter()
            .map(|id| format!("chrome-extension://{id}/"))
            .collect(),
    };
    Ok(serde_json::to_vec_pretty(&manifest)?)
}

/// Prior-manifest snapshot for registration rollback (B-P3): `Absent` and `Unreadable`
/// must not be conflated, or a failed registration would delete a prior oversize/unreadable
/// manifest on rollback instead of leaving it alone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ManifestSnapshot {
    Absent,
    Present(Vec<u8>),
    Unreadable,
}

/// HKCU and manifest-file operations behind the native-host registration, so install and
/// uninstall cleanup can be unit-tested without writing the real registry or `%APPDATA%`.
trait RegistrationBackend {
    fn read_default(&self, subkey: &str) -> KeyState;
    fn write_default(&self, subkey: &str, value: &str) -> Result<(), RegError>;
    fn delete_key(&self, subkey: &str) -> Result<(), RegError>;
    fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), RegError>;
    fn read_manifest(&self, path: &Path) -> ManifestSnapshot;
    fn write_manifest(&self, path: &Path, bytes: &[u8]) -> Result<(), RegError>;
    fn remove_manifest(&self, path: &Path) -> Result<(), RegError>;
}

struct WindowsBackend;

impl RegistrationBackend for WindowsBackend {
    fn read_default(&self, subkey: &str) -> KeyState {
        read_hkcu_default_sz(subkey)
    }

    fn write_default(&self, subkey: &str, value: &str) -> Result<(), RegError> {
        write_hkcu_default_sz(subkey, value)
    }

    fn delete_key(&self, subkey: &str) -> Result<(), RegError> {
        delete_hkcu_key(subkey)
    }

    fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), RegError> {
        delete_hkcu_value(subkey, value_name)
    }

    fn read_manifest(&self, path: &Path) -> ManifestSnapshot {
        if let Some(bytes) = atomic_fs::read_capped(path, 64 * 1024) {
            return ManifestSnapshot::Present(bytes);
        }
        // `read_capped` also returns `None` for an unreadable/oversize/reparse file; only a
        // genuinely missing path is `Absent`, everything else must survive a rollback.
        match std::fs::symlink_metadata(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => ManifestSnapshot::Absent,
            _ => ManifestSnapshot::Unreadable,
        }
    }

    fn write_manifest(&self, path: &Path, bytes: &[u8]) -> Result<(), RegError> {
        atomic_fs::write_atomic(path, bytes).map_err(RegError::from)
    }

    fn remove_manifest(&self, path: &Path) -> Result<(), RegError> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(FsError::Io {
                path: path.to_path_buf(),
                source,
            }
            .into()),
        }
    }
}

/// Writes `%APPDATA%\LeanGet\leanget-host.json` and registers it under `HKCU`
/// for Chrome, Brave, and Edge without requiring admin/UAC.
///
/// All-or-nothing: the host executable must exist, and if any registry key fails to write, the
/// keys written so far and the manifest file are restored to their previous state.
pub fn register_native_host(extension_id: &str, host_exe_path: &Path) -> Result<PathBuf, RegError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("register-native-host") {
        let _ = (extension_id, host_exe_path);
        return Ok(host_manifest_path());
    }
    register_native_host_with(
        &WindowsBackend,
        extension_id,
        host_exe_path,
        &host_manifest_path(),
    )
}

fn register_native_host_with(
    backend: &impl RegistrationBackend,
    extension_id: &str,
    host_exe_path: &Path,
    manifest_path: &Path,
) -> Result<PathBuf, RegError> {
    let json_bytes = build_manifest_json(extension_id, host_exe_path)?;
    ensure_host_exe_exists(host_exe_path)?;

    let previous_manifest = backend.read_manifest(manifest_path);
    backend.write_manifest(manifest_path, &json_bytes)?;

    let manifest_str = manifest_path.to_string_lossy().into_owned();
    let registered = apply_all_or_rollback(
        &BROWSER_KEY_PATHS,
        |subkey| backend.read_default(subkey),
        |subkey| backend.write_default(subkey, &manifest_str),
        |subkey, previous| match previous {
            KeyState::Value(value) => {
                let _ = backend.write_default(subkey, &value);
            }
            KeyState::NotFound => {
                let _ = backend.delete_key(subkey);
            }
            KeyState::Unreadable => {}
        },
    );

    if let Err(err) = registered {
        // Best-effort rollback: restore errors are deliberately swallowed here (as with the
        // registry-key rollback above) so the caller sees the original registration error.
        match previous_manifest {
            ManifestSnapshot::Present(bytes) => {
                let _ = backend.write_manifest(manifest_path, &bytes);
            }
            ManifestSnapshot::Absent => {
                let _ = backend.remove_manifest(manifest_path);
            }
            // B-P3: the prior manifest could not be snapshotted (unreadable/oversize), so
            // deleting it would destroy content we never captured; leave the file alone.
            ManifestSnapshot::Unreadable => {}
        }
        return Err(err);
    }

    Ok(manifest_path.to_path_buf())
}

/// Removes the browser-bridge registration and the login autostart value for the Velopack
/// uninstall hook: the three native-messaging keys, `%APPDATA%\LeanGet\leanget-host.json`, the
/// `Run` value that `set_autostart(false, ..)` deletes, and any store-extension `update_url`
/// values `offer_extension` wrote. User data (`config.toml`, `state.toml`, downloads) is kept.
///
/// Best-effort: every step runs even when an earlier one fails, and the first error is returned.
pub fn unregister_native_host() -> Result<(), RegError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("unregister-native-host") {
        return Ok(());
    }
    unregister_native_host_with(&WindowsBackend, &host_manifest_path())
}

fn unregister_native_host_with(
    backend: &impl RegistrationBackend,
    manifest_path: &Path,
) -> Result<(), RegError> {
    let mut first_err = None;
    for &subkey in &BROWSER_KEY_PATHS {
        keep_first_error(&mut first_err, backend.delete_key(subkey));
    }
    keep_first_error(&mut first_err, backend.remove_manifest(manifest_path));
    keep_first_error(
        &mut first_err,
        backend.delete_value(RUN_SUBKEY, RUN_VALUE_NAME),
    );
    // B-P3: also remove the `update_url` values `offer_extension` may have written (only the
    // values, not the Extensions keys themselves, and only for configured store IDs).
    delete_update_url_values(backend, &mut first_err, &offered_extension_subkeys());
    first_err.map_or(Ok(()), Err)
}

fn delete_update_url_values(
    backend: &impl RegistrationBackend,
    first_err: &mut Option<RegError>,
    subkeys: &[String],
) {
    for subkey in subkeys {
        keep_first_error(first_err, backend.delete_value(subkey, "update_url"));
    }
}

fn keep_first_error(first: &mut Option<RegError>, result: Result<(), RegError>) {
    if let Err(err) = result
        && first.is_none()
    {
        *first = Some(err);
    }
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
        manifest_exists: manifest_targets_host(&manifest_path, host_exe_path),
        host_exe_exists: host_exe_path.exists(),
        chrome_registered: matches!(
            read_hkcu_default_sz(BROWSER_KEY_PATHS[0]),
            KeyState::Value(v) if v.eq_ignore_ascii_case(&expected)
        ),
        brave_registered: matches!(
            read_hkcu_default_sz(BROWSER_KEY_PATHS[1]),
            KeyState::Value(v) if v.eq_ignore_ascii_case(&expected)
        ),
        edge_registered: matches!(
            read_hkcu_default_sz(BROWSER_KEY_PATHS[2]),
            KeyState::Value(v) if v.eq_ignore_ascii_case(&expected)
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
pub fn set_autostart(
    enabled: bool,
    exe_path: &Path,
    start_minimized: bool,
) -> Result<(), RegError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("set-autostart") {
        let _ = (enabled, exe_path, start_minimized);
        return Ok(());
    }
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

    // SAFETY: `hkey` is an open registry key from `RegCreateKeyExW`; there are no early
    // returns between creation and `RegCloseKey` below, so the handle is always closed.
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

/// Best-effort removal of a key this module created (used by rollback and uninstall). A missing
/// key or parent is not an error.
fn delete_hkcu_key(subkey: &str) -> Result<(), RegError> {
    let wide_subkey = HSTRING::from(subkey);
    // SAFETY: `wide_subkey` is a null-terminated UTF-16 key path; the key has no subkeys.
    let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &wide_subkey) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        Ok(())
    } else {
        Err(RegError::Registry(status.0))
    }
}

fn delete_hkcu_value(subkey: &str, value_name: &str) -> Result<(), RegError> {
    let wide_subkey = HSTRING::from(subkey);
    let mut hkey = Default::default();

    // SAFETY: Opens `HKCU\subkey` with write access if it exists.
    let open_status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &wide_subkey, None, KEY_WRITE, &mut hkey) };
    if open_status == ERROR_FILE_NOT_FOUND || open_status == ERROR_PATH_NOT_FOUND {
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

    if del_status == ERROR_SUCCESS
        || del_status == ERROR_FILE_NOT_FOUND
        || del_status == ERROR_PATH_NOT_FOUND
    {
        Ok(())
    } else {
        Err(RegError::Registry(del_status.0))
    }
}

enum KeyState {
    NotFound,
    Value(String),
    Unreadable,
}

fn read_hkcu_default_sz(subkey: &str) -> KeyState {
    read_default_sz(HKEY_CURRENT_USER, subkey)
}

fn read_default_sz(root: HKEY, subkey: &str) -> KeyState {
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
        return KeyState::NotFound;
    }
    if status != ERROR_SUCCESS {
        return KeyState::Unreadable;
    }
    if bytes_len > MAX_DEFAULT_SZ_BYTES {
        return KeyState::Unreadable;
    }
    if bytes_len < 2 {
        return KeyState::Value(String::new());
    }

    let mut buf = vec![0u16; (bytes_len as usize).div_ceil(2)];
    let mut actual_bytes = bytes_len;
    // SAFETY: `buf` is allocated with `bytes_len.div_ceil(2)` `u16`s, so its byte capacity
    // is at least `bytes_len`; `actual_bytes` is clamped to `buf.len()` after the call.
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
        return KeyState::NotFound;
    }
    if status != ERROR_SUCCESS {
        return KeyState::Unreadable;
    }

    let len_u16 = (actual_bytes as usize / 2).min(buf.len());
    let slice = &buf[..len_u16];
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    KeyState::Value(String::from_utf16_lossy(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    const MANIFEST: &str = r"C:\Users\Test\AppData\Roaming\LeanGet\leanget-host.json";

    /// In-memory HKCU + manifest file so registration and uninstall tests never touch the real
    /// user registry or `%APPDATA%`.
    #[derive(Default)]
    struct FakeBackend {
        keys: RefCell<BTreeMap<String, String>>,
        manifest: RefCell<Option<Vec<u8>>>,
        run_value: RefCell<Option<String>>,
        fail_write_subkey: RefCell<Option<String>>,
        fail_remove_manifest: Cell<bool>,
        manifest_unreadable: Cell<bool>,
        deleted_values: RefCell<Vec<(String, String)>>,
    }

    impl FakeBackend {
        /// A complete registration for `manifest` plus a `Run` value, as an installed copy leaves
        /// it behind.
        fn with_registration(manifest: &Path) -> Self {
            let backend = Self::default();
            for subkey in BROWSER_KEY_PATHS {
                backend
                    .keys
                    .borrow_mut()
                    .insert(subkey.to_string(), manifest.to_string_lossy().into_owned());
            }
            *backend.manifest.borrow_mut() = Some(b"previous manifest".to_vec());
            *backend.run_value.borrow_mut() = Some(r#""C:\Apps\leanget.exe" --tray"#.to_string());
            backend
        }
    }

    impl RegistrationBackend for FakeBackend {
        fn read_default(&self, subkey: &str) -> KeyState {
            match self.keys.borrow().get(subkey) {
                Some(value) => KeyState::Value(value.clone()),
                None => KeyState::NotFound,
            }
        }

        fn write_default(&self, subkey: &str, value: &str) -> Result<(), RegError> {
            if self.fail_write_subkey.borrow().as_deref() == Some(subkey) {
                return Err(RegError::Registry(5));
            }
            self.keys
                .borrow_mut()
                .insert(subkey.to_string(), value.to_string());
            Ok(())
        }

        fn delete_key(&self, subkey: &str) -> Result<(), RegError> {
            self.keys.borrow_mut().remove(subkey);
            Ok(())
        }

        fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), RegError> {
            self.deleted_values
                .borrow_mut()
                .push((subkey.to_string(), value_name.to_string()));
            if (subkey, value_name) == (RUN_SUBKEY, RUN_VALUE_NAME) {
                *self.run_value.borrow_mut() = None;
            }
            Ok(())
        }

        fn read_manifest(&self, _path: &Path) -> ManifestSnapshot {
            if self.manifest_unreadable.get() {
                return ManifestSnapshot::Unreadable;
            }
            match self.manifest.borrow().clone() {
                Some(bytes) => ManifestSnapshot::Present(bytes),
                None => ManifestSnapshot::Absent,
            }
        }

        fn write_manifest(&self, _path: &Path, bytes: &[u8]) -> Result<(), RegError> {
            *self.manifest.borrow_mut() = Some(bytes.to_vec());
            Ok(())
        }

        fn remove_manifest(&self, _path: &Path) -> Result<(), RegError> {
            if self.fail_remove_manifest.get() {
                return Err(RegError::Registry(5));
            }
            *self.manifest.borrow_mut() = None;
            Ok(())
        }
    }

    #[test]
    fn unregister_removes_browser_keys_manifest_and_autostart_value() {
        let manifest = Path::new(MANIFEST);
        let backend = FakeBackend::with_registration(manifest);

        unregister_native_host_with(&backend, manifest).expect("unregister");

        assert!(backend.keys.borrow().is_empty());
        assert!(backend.manifest.borrow().is_none());
        assert!(backend.run_value.borrow().is_none());
    }

    #[test]
    fn unregister_is_ok_when_nothing_is_registered() {
        let backend = FakeBackend::default();
        assert!(unregister_native_host_with(&backend, Path::new(MANIFEST)).is_ok());
    }

    #[test]
    fn unregister_keeps_going_after_a_failed_step_and_returns_the_first_error() {
        let manifest = Path::new(MANIFEST);
        let backend = FakeBackend::with_registration(manifest);
        backend.fail_remove_manifest.set(true);

        let result = unregister_native_host_with(&backend, manifest);

        assert!(matches!(result, Err(RegError::Registry(5))));
        assert!(
            backend.keys.borrow().is_empty(),
            "the browser keys must still be removed"
        );
        assert!(
            backend.run_value.borrow().is_none(),
            "the autostart value must still be removed"
        );
    }

    #[test]
    fn registration_points_all_browsers_at_the_manifest_and_writes_the_host_path() {
        let backend = FakeBackend::default();
        let manifest = Path::new(MANIFEST);
        let host_exe = std::env::current_exe().expect("current exe");

        register_native_host_with(&backend, DEFAULT_EXTENSION_ID, &host_exe, manifest)
            .expect("register");

        let keys = backend.keys.borrow();
        assert_eq!(keys.len(), BROWSER_KEY_PATHS.len());
        for subkey in BROWSER_KEY_PATHS {
            assert_eq!(keys.get(subkey).map(String::as_str), Some(MANIFEST));
        }
        drop(keys);

        let bytes = backend.manifest.borrow().clone().expect("manifest written");
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).expect("manifest json");
        assert_eq!(parsed["path"], host_exe.to_string_lossy().as_ref());
    }

    #[test]
    fn failed_registration_restores_previous_keys_and_manifest() {
        let backend = FakeBackend::with_registration(Path::new(MANIFEST));
        backend
            .keys
            .borrow_mut()
            .insert(BROWSER_KEY_PATHS[1].to_string(), "old-brave".to_string());
        *backend.fail_write_subkey.borrow_mut() = Some(BROWSER_KEY_PATHS[2].to_string());

        let result = register_native_host_with(
            &backend,
            DEFAULT_EXTENSION_ID,
            &std::env::current_exe().expect("current exe"),
            Path::new(MANIFEST),
        );

        assert!(matches!(result, Err(RegError::Registry(5))));
        let keys = backend.keys.borrow();
        assert_eq!(
            keys.get(BROWSER_KEY_PATHS[0]).map(String::as_str),
            Some(MANIFEST)
        );
        assert_eq!(
            keys.get(BROWSER_KEY_PATHS[1]).map(String::as_str),
            Some("old-brave")
        );
        assert_eq!(
            keys.get(BROWSER_KEY_PATHS[2]).map(String::as_str),
            Some(MANIFEST),
            "the failing key must be restored to its previous value"
        );
        drop(keys);
        assert_eq!(
            backend.manifest.borrow().as_deref(),
            Some(b"previous manifest".as_slice())
        );
    }

    #[test]
    fn failed_registration_leaves_an_unreadable_prior_manifest_alone() {
        // B-P3: an unreadable/oversize prior manifest is neither deleted nor "restored"
        // on rollback; the file the failed attempt already wrote stays in place.
        let backend = FakeBackend::with_registration(Path::new(MANIFEST));
        backend.manifest_unreadable.set(true);
        *backend.fail_write_subkey.borrow_mut() = Some(BROWSER_KEY_PATHS[2].to_string());

        let result = register_native_host_with(
            &backend,
            DEFAULT_EXTENSION_ID,
            &std::env::current_exe().expect("current exe"),
            Path::new(MANIFEST),
        );

        assert!(matches!(result, Err(RegError::Registry(5))));
        let manifest = backend.manifest.borrow();
        assert!(
            manifest.is_some(),
            "rollback must not delete an unreadable prior manifest"
        );
        assert_ne!(
            manifest.as_deref(),
            Some(b"previous manifest".as_slice()),
            "rollback must not pretend it could restore bytes it never snapshot"
        );
    }

    #[test]
    fn unregister_deletes_update_url_values_for_offered_external_extensions() {
        // B-P3: only the update_url values offer_extension wrote are deleted.
        let backend = FakeBackend::default();
        let subkeys = vec![
            ChromiumBrowser::Chrome.external_extension_subkey(DEFAULT_EXTENSION_ID),
            ChromiumBrowser::Edge.external_extension_subkey(DEFAULT_EXTENSION_ID),
        ];
        let mut first_err = None;
        delete_update_url_values(&backend, &mut first_err, &subkeys);
        assert!(first_err.is_none());
        assert_eq!(
            *backend.deleted_values.borrow(),
            vec![
                (subkeys[0].clone(), "update_url".to_string()),
                (subkeys[1].clone(), "update_url".to_string()),
            ]
        );

        // The production list stays conditional on a configured store ID per browser.
        let offered = offered_extension_subkeys();
        for browser in ChromiumBrowser::ALL {
            let expected = browser
                .store_extension_id()
                .filter(|store_id| validate_extension_id(store_id))
                .map(|store_id| browser.external_extension_subkey(store_id));
            match expected {
                Some(subkey) => assert!(offered.contains(&subkey), "{subkey} must be offered"),
                None => assert!(
                    !offered.contains(&browser.external_extension_subkey(DEFAULT_EXTENSION_ID)),
                    "{browser:?} has no store listing, so no subkey may be deleted"
                ),
            }
        }
    }

    #[test]
    fn validates_chromium_extension_ids() {
        assert!(validate_extension_id(DEFAULT_EXTENSION_ID));
        assert!(validate_extension_id("abcdefghijklmnopabcdefghijklmnop"));
        assert!(!validate_extension_id("short"));
        assert!(!validate_extension_id("ABCDEFGHIJKLMNOPABCDEFGHIJKLMNOP"));
        assert!(!validate_extension_id("abcdefghijklmnopabcdefghijklmnoq"));
    }

    #[test]
    fn hkcu_browser_path_must_stay_inside_its_program_files_root() {
        let base =
            std::env::temp_dir().join(format!("leanget_app_path_rule_{}", std::process::id()));
        let root = base.join("ProgramFiles");
        let inside = root.join("Chrome").join("chrome.exe");
        let outside = base.join("UserApp").join("chrome.exe");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(inside.parent().expect("inside parent")).expect("mkdir inside");
        std::fs::create_dir_all(outside.parent().expect("outside parent")).expect("mkdir outside");
        std::fs::write(&inside, b"exe").expect("write inside");
        std::fs::write(&outside, b"exe").expect("write outside");
        assert!(is_under_any_root(&inside, std::slice::from_ref(&root)));
        assert!(!is_under_any_root(&outside, std::slice::from_ref(&root)));
        let _ = std::fs::remove_dir_all(&base);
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
    fn offer_extension_is_off_without_a_store_listing() {
        for browser in ChromiumBrowser::ALL {
            if browser.store_extension_id().is_none() {
                assert!(!offer_extension(browser).expect("no store listing, nothing written"));
            }
        }
        for id in [CHROME_STORE_EXTENSION_ID, EDGE_STORE_EXTENSION_ID]
            .into_iter()
            .flatten()
        {
            assert!(
                validate_extension_id(id),
                "store ID {id} must be a valid extension ID"
            );
        }
        assert_eq!(ChromiumBrowser::Brave.store_update_url(), CHROME_UPDATE_URL);
        assert_eq!(ChromiumBrowser::Edge.store_update_url(), EDGE_UPDATE_URL);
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
        let origins: Vec<&str> = parsed["allowed_origins"]
            .as_array()
            .expect("origin list")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(
            origins[0],
            format!("chrome-extension://{DEFAULT_EXTENSION_ID}/")
        );
        assert!(origins.contains(&"chrome-extension://abcdefghijklmnopabcdefghijklmnop/"));
    }

    #[test]
    fn allowed_ids_keep_the_pinned_id_and_add_a_valid_configured_one_once() {
        let base = allowed_extension_ids(DEFAULT_EXTENSION_ID);
        assert_eq!(base[0], DEFAULT_EXTENSION_ID);
        assert_eq!(
            base.iter()
                .filter(|id| id.as_str() == DEFAULT_EXTENSION_ID)
                .count(),
            1,
            "the default ID must not be listed twice"
        );

        let custom = allowed_extension_ids(" abcdefghijklmnopabcdefghijklmnop ");
        assert_eq!(custom.len(), base.len() + 1);
        assert_eq!(
            custom.last().map(String::as_str),
            Some("abcdefghijklmnopabcdefghijklmnop")
        );

        assert_eq!(
            allowed_extension_ids("not-an-id"),
            base,
            "an invalid ID is ignored"
        );
        assert!(build_manifest_json("not-an-id", Path::new("x.exe")).is_err());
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

    #[test]
    fn a_manifest_pointing_at_an_old_executable_is_not_registered() {
        let dir = std::env::temp_dir().join(format!(
            "leanget_host_manifest_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let manifest = dir.join("leanget-host.json");
        let current = dir.join("leanget-host.exe");
        let stale = dir.join("old").join("leanget-host.exe");
        std::fs::write(
            &manifest,
            serde_json::to_vec(&serde_json::json!({ "path": stale.to_string_lossy() }))
                .expect("json"),
        )
        .expect("manifest");

        assert!(!manifest_targets_host(&manifest, &current));
        assert!(manifest_targets_host(&manifest, &stale));
        if cfg!(windows) {
            // Windows comparison is case-insensitive and tolerates a verbatim prefix.
            let odd = format!("\\\\?\\{}", current.to_string_lossy().to_uppercase());
            std::fs::write(
                &manifest,
                serde_json::to_vec(&serde_json::json!({ "path": odd })).expect("json"),
            )
            .expect("manifest");
            assert!(manifest_targets_host(&manifest, &current));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_verbatim_unc_manifest_matches_the_expanded_unc_host_path() {
        let dir = std::env::temp_dir().join(format!(
            "leanget_host_unc_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let manifest = dir.join("leanget-host.json");
        let manifest_path = r"\\server\share\apps\leanget-host.exe";
        let verbatim_host = Path::new(r"\\?\UNC\server\share\apps\leanget-host.exe");
        let stale_host = Path::new(r"\\?\UNC\server\share\old\leanget-host.exe");
        std::fs::write(
            &manifest,
            serde_json::to_vec(&serde_json::json!({ "path": manifest_path })).expect("json"),
        )
        .expect("manifest");

        assert!(manifest_targets_host(&manifest, verbatim_host));
        assert!(!manifest_targets_host(&manifest, stale_host));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_backend_read_manifest_enforces_size_cap() {
        let dir = std::env::temp_dir().join(format!(
            "leanget_manifest_cap_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("leanget-host.json");
        let backend = WindowsBackend;

        std::fs::write(&path, b"{}").expect("write small");
        assert_eq!(
            backend.read_manifest(&path),
            ManifestSnapshot::Present(b"{}".to_vec())
        );
        assert_eq!(
            backend.read_manifest(&dir.join("missing")),
            ManifestSnapshot::Absent,
            "a missing manifest is Absent, not Unreadable"
        );

        std::fs::write(&path, vec![b'x'; 64 * 1024 + 1]).expect("write oversized");
        assert_eq!(
            backend.read_manifest(&path),
            ManifestSnapshot::Unreadable,
            "oversized manifest must be Unreadable so rollback leaves it alone"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

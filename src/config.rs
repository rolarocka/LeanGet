use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::core::log_redact::redact_log_text;
use crate::core::model::{DownloadItem, DownloadStatus, PendingPostProcessing, PersistedStats};
use crate::io::atomic_fs::{self, FsError};

/// Explicit entry caps: the 16 MiB file cap alone would allow tens of
/// thousands of tiny rows/rules, making snapshot/persist/filter/duplicate
/// work unbounded. Excess is dropped at load (and logged); the settings UI
/// refuses new rules past the cap.
pub const MAX_STATE_ITEMS: usize = 10_000;
pub const MAX_SITE_RULES: usize = 256;
/// Bound for remembered corrupt-backup notices (LG-R15-008): only the most
/// recent paths are kept, so a repeatedly corrupting file cannot grow the
/// config without bound.
pub const MAX_DISMISSED_CORRUPT_BACKUPS: usize = 32;
pub const MAX_PENDING_CORRUPT_NOTICES: usize = 32;
/// On-disk format versions. Written on every save; a higher version than
/// this build knows still loads field-wise (unknown keys are preserved in
/// `extra`), never resets to defaults.
pub const CONFIG_FORMAT_VERSION: u32 = 1;
pub const STATE_FORMAT_VERSION: u32 = 1;
/// Bounds for the persisted global speed limit (LG-R18-007), mirroring the
/// custom-speed UI in `ui/main_view.rs`: `0` means unlimited, any other
/// value must be at least 10 KiB/s and at most 1_000_000 MB/s (the UI cap,
/// expressed in bytes/sec). A hand-edited persisted value outside the range
/// is clamped by `Config::normalize` with a diagnostic note, exactly like
/// the UI raises/caps entered values.
pub const MIN_GLOBAL_SPEED_LIMIT_BPS: u64 = 10 * 1024;
pub const MAX_GLOBAL_SPEED_LIMIT_BPS: u64 = 1_000_000 * 1024 * 1024;
/// Bounds for the optional per-connection slow-drip time budget (D-01).
/// `None` (or `Some(0)` normalized to `None`) disables the cap so
/// intentionally slow links and Focus Mode are unaffected.
pub const MIN_MAX_CONNECTION_SECS: u64 = 60;
pub const MAX_MAX_CONNECTION_SECS: u64 = 86_400;

/// A corrupt-file recovery staged in the config by a process that has no UI
/// surface of its own (the `--register-native-host` CLI path, LG-R15-008).
/// The next GUI start drains it into the in-app notice queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCorruptNotice {
    /// `"config"` or `"state"` (see `CorruptFileKind` in `ui`).
    pub kind: String,
    /// `Path::display()` of the `.corrupt` backup.
    pub backup_path: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("filesystem error: {0}")]
    Fs(#[from] FsError),
    #[error("TOML serialization error: {0}")]
    Serialize(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    /// Graphite dark: tonal surfaces instead of pure black.
    Dark,
    OledDark,
    /// Warm light theme on `#F2F0EF`.
    OffWhite,
    /// Neutral dark theme on `#151515`.
    Carbon,
    /// Neutral dark theme on `#202020`.
    Charcoal,
}

impl ThemeMode {
    /// Base background (`0xRRGGBB`) of the presets that are defined by a single colour. Surfaces,
    /// text and borders are derived from it exactly like a custom background.
    pub fn preset_bg(self) -> Option<u32> {
        match self {
            Self::OffWhite => Some(0xF2F0EF),
            Self::Carbon => Some(0x151515),
            Self::Charcoal => Some(0x202020),
            Self::System | Self::Light | Self::Dark | Self::OledDark => None,
        }
    }
}

/// Accent colour family used for primary actions, links and selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    #[default]
    Sky,
    Cyan,
    Indigo,
    Emerald,
    Violet,
    Rose,
    Crimson,
    Amber,
    Orange,
    Mono,
}

/// Strength of borders and secondary text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContrastMode {
    #[default]
    Default,
    Strong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    MinimizeToTray,
    #[default]
    Quit,
}

/// Deserialization default for configs written before `close_behavior`
/// existed: those builds always minimized to the tray on close, so a missing
/// field keeps that behavior instead of silently flipping to `Quit` via the
/// enum/container default. New configs still default to `Quit`
/// (`Config::default`), which is only used when a config is created fresh.
fn legacy_default_close_behavior() -> CloseBehavior {
    CloseBehavior::MinimizeToTray
}

/// Deserialization default for boolean settings that must stay on for configs
/// written before the field existed (LG-023 clipboard monitor).
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LastVisibleMode {
    #[default]
    Full,
    Mini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BrowserDownloadBehavior {
    #[default]
    StayInTray,
    ShowMini,
    ShowFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MiniBackdrop {
    #[default]
    None,
    Acrylic,
    Mica,
}

/// Row spacing of the download list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AfterCompletionAction {
    #[default]
    None,
    OpenFolder,
    Sleep,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SiteRule {
    pub domain: String,
    pub subfolder: Option<String>,
    pub max_connections: Option<u8>,
    pub show_mini: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleConfig {
    pub enabled: bool,
    pub start_hour: u8,
    pub end_hour: u8,
    pub queue_only_in_window: bool,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            start_hour: 0,
            end_hour: 7,
            queue_only_in_window: true,
        }
    }
}

impl ScheduleConfig {
    /// Sets the window hours, rejecting anything outside `0..=23` instead of
    /// wrapping it (`25 % 24 == 1` would silently move the window). On error
    /// `self` is left unchanged; the caller surfaces the message (the settings
    /// UI shows it as its schedule error, per `apply_schedule_hours`).
    pub fn try_set_hours(&mut self, start_hour: u8, end_hour: u8) -> Result<(), String> {
        if start_hour > 23 || end_hour > 23 {
            return Err("Hours must be between 0 and 23".to_string());
        }
        self.start_hour = start_hour;
        self.end_hour = end_hour;
        Ok(())
    }

    pub fn normalize(&mut self) {
        // Reject, never wrap: an out-of-range hour in a hand-edited/persisted
        // config must not silently become a different window (`25 -> 1`).
        // Reset the pair to the default window and leave a diagnostic trail.
        if self.start_hour > 23 || self.end_hour > 23 {
            crate::io::diag::note(&format!(
                "reset schedule hours {}..{} (outside 0..=23) to the default window",
                self.start_hour, self.end_hour
            ));
            let default = Self::default();
            self.start_hour = default.start_hour;
            self.end_hour = default.end_hour;
        }
    }

    /// Returns true if `hour` (`0..=23`) falls inside `[start_hour, end_hour)`.
    /// Supports both daytime windows (e.g. `9..17`) and overnight windows (e.g. `23..7`).
    /// Equal start/end hours are an empty window: the settings copy promises
    /// queued downloads "only start between these hours", and no hour lies in
    /// `[h, h)`, so an enabled schedule with equal hours is never active.
    pub fn is_active_at_hour(&self, hour: u8) -> bool {
        let h = hour % 24;
        if !self.enabled {
            return true;
        }
        if self.start_hour == self.end_hour {
            return false;
        }
        if self.start_hour < self.end_hour {
            h >= self.start_hour && h < self.end_hour
        } else {
            h >= self.start_hour || h < self.end_hour
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniWindowPos {
    pub x: i32,
    pub y: i32,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

/// Last user-chosen size of the main window, in logical (DPI-independent) pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MainWindowSize {
    pub width: u32,
    pub height: u32,
}

impl MainWindowSize {
    pub const DEFAULT_WIDTH: u32 = 760;
    pub const DEFAULT_HEIGHT: u32 = 520;
    /// Matches `window_min_size` in `main.rs`: narrower windows clip the toolbar and status bar.
    const MIN_WIDTH: u32 = 640;
    const MIN_HEIGHT: u32 = 400;
    const MAX_WIDTH: u32 = 7680;
    const MAX_HEIGHT: u32 = 4320;

    /// Keeps a stored size inside a range that can never produce an unusable window.
    pub fn clamped(self) -> Self {
        Self {
            width: self.width.clamp(Self::MIN_WIDTH, Self::MAX_WIDTH),
            height: self.height.clamp(Self::MIN_HEIGHT, Self::MAX_HEIGHT),
        }
    }
}

/// Parses `#RRGGBB` or `RRGGBB` into a 24-bit `0xRRGGBB` value.
pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

/// Formats `0xRRGGBB` as uppercase `#RRGGBB`.
pub fn format_hex_rgb(hex: u32) -> String {
    format!("#{:06X}", hex & 0x00ff_ffff)
}

/// Normalizes a user-entered site-rule domain to the form `matching_site_rule` compares against.
/// Scheme, port, path, whitespace and empty labels are rejected so a saved rule cannot be a no-op.
///
/// Matching is host-only: a rule carries no scheme or port, so the scheme/port
/// of a download URL are ignored when matching (port-aware rules would be a
/// behaviour change and are out of scope here).
///
/// Unicode domains are punycode-encoded via `Url::host_str()` (the same form
/// `Url::host_str()` returns for a download URL), so a rule entered as
/// `münchen.de` actually matches that host instead of never matching its
/// `xn--mnchen-3ya.de` form. No new dependency: the `url` crate's IDNA
/// handling does the encoding.
pub fn normalize_site_domain(raw: &str) -> Result<String, String> {
    const HINT: &str = "Enter a valid domain (e.g. github.com)";
    let domain = raw
        .trim()
        .to_ascii_lowercase()
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_string();
    if domain.is_empty()
        || !domain.contains('.')
        || domain.split('.').any(|label| {
            label.is_empty()
                || label.chars().any(|c| {
                    c.is_whitespace() || matches!(c, '/' | '\\' | ':' | '?' | '#' | '@' | '[' | ']')
                })
        })
    {
        return Err(HINT.to_string());
    }
    // The checks above run first, so a scheme/port/path can never slip in
    // through the URL parse below; it only canonicalizes (IDNA/punycode,
    // lowercasing) the already-validated host.
    let parsed = Url::parse(&format!("https://{domain}")).map_err(|_| HINT.to_string())?;
    let domain = parsed
        .host_str()
        .ok_or_else(|| HINT.to_string())?
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_string();
    if domain.is_empty() || !domain.contains('.') || domain.split('.').any(|label| label.is_empty())
    {
        return Err(HINT.to_string());
    }
    Ok(domain)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Format version of the file this was loaded from / will be saved as.
    #[serde(default)]
    pub config_version: u32,
    pub download_dir: PathBuf,
    pub global_speed_limit_bps: u64,
    pub max_concurrent_downloads: usize,
    pub segments_per_download: u8,
    pub theme: ThemeMode,
    #[serde(default = "legacy_default_close_behavior")]
    pub close_behavior: CloseBehavior,
    pub extension_id: String,
    pub mini_window_pos: Option<MiniWindowPos>,
    /// Size of the main window when it was last resized; restored on the next start.
    pub main_window_size: Option<MainWindowSize>,
    pub last_visible_mode: LastVisibleMode,
    pub start_with_windows: bool,
    pub start_minimized_to_tray: bool,
    pub on_browser_download: BrowserDownloadBehavior,
    pub notify_on_complete: bool,
    pub auto_clear_completed_on_exit: bool,
    pub organize_by_file_type: bool,
    pub accent: AccentColor,
    pub contrast: ContrastMode,
    pub show_segment_progress: bool,
    /// Optional custom `#RRGGBB` accent colour overriding `accent` when valid.
    pub custom_accent_hex: Option<String>,
    /// Optional custom `#RRGGBB` background colour overriding the theme's base background.
    pub custom_bg_hex: Option<String>,
    /// Opacity percentage (`35..=100`) used when Mini-View transparency is enabled.
    pub mini_opacity_pct: u8,
    /// Whether Mini-View transparency is currently active.
    pub mini_opacity_enabled: bool,
    /// Optional HTTP/HTTPS proxy URL (`http://host:port`) for downloads.
    pub proxy_url: Option<String>,
    /// Persisted (LG-R17-001): the stored proxy was sealed for another
    /// Windows user/machine and had to be dropped at load. The engine turns
    /// this into a blocking sentinel so downloads do not silently go direct
    /// (bypassing an intended proxy = IP leak) until the user reconfigures.
    /// Persisting matters: a `#[serde(skip)]` flag was lost on the next
    /// unrelated `update_config` save (which also persisted `proxy_url =
    /// None`), so the following start silently connected directly. Cleared
    /// only on a successful unseal or when the user explicitly applies /
    /// clears the proxy in Settings. Old files without the key default to
    /// `false`.
    #[serde(default)]
    pub proxy_unseal_failed: bool,
    /// Transient (never serialized under its own key): the original sealed
    /// `proxy_url` string dropped at load because it could not be unsealed
    /// here. While `proxy_unseal_failed` is active, `save_to` writes this
    /// blob back into `proxy_url` verbatim, so an unrelated save does not
    /// destroy the credentialed proxy — it can unseal again under the
    /// original user/machine. Cleared together with the sentinel.
    #[serde(skip)]
    pub proxy_sealed_blob_backup: Option<String>,
    /// LG-R17-004 one-time migration marker: absent/false in files written
    /// before sealing was enforced (legacy plaintext accepted on load, then
    /// sealed on the next save); `true` once a save of this file has run
    /// through the sealing save path. With the marker set, a *credentialed*
    /// plaintext proxy (userinfo / raw `@`) is treated as an unseal failure
    /// (dropped + `proxy_unseal_failed` sentinel) instead of being trusted,
    /// so a hand-downgraded config cannot reintroduce a plaintext password.
    /// A proxy without userinfo carries no credentials and stays plaintext
    /// by design (LG-009), including after the marker. The `.leanget.meta`
    /// sidecar URL is deliberately OUT of scope: resume metadata is
    /// unauthenticated plaintext by status quo (no sealing/integrity promise
    /// to downgrade from), so this marker guards only the credentialed
    /// fields that `save_to` actually seals — proxy here, referrers in state.
    #[serde(default)]
    pub sealed_v1: bool,
    /// Automatically extract supported archives (`.zip`, `.tar.gz`, `.tgz`, `.tar`) on completion.
    #[serde(alias = "auto_extract_archives")]
    pub auto_extract_zip: bool,
    /// Move the archive file to the Windows Recycle Bin after a successful auto-extraction.
    pub recycle_archive_after_extract: bool,
    /// Write Windows Mark-of-the-Web (`:Zone.Identifier`) NTFS stream on downloaded files.
    pub write_zone_identifier: bool,
    /// Watch the clipboard for download links/digests (main-window sniffer, LG-023).
    /// Defaults to on for old configs without the field, preserving prior behaviour.
    #[serde(default = "default_true")]
    pub clipboard_monitor: bool,
    /// Windows 11 backdrop material for Mini-View (`none`, `acrylic`, `mica`).
    pub mini_backdrop: MiniBackdrop,
    /// Windows 11 backdrop material for the main window (`none`, `acrylic`, `mica`).
    pub main_backdrop: MiniBackdrop,
    /// Follow the Windows accent colour instead of `accent` / `custom_accent_hex`.
    pub use_windows_accent: bool,
    /// Download list row spacing.
    pub density: Density,
    /// Collapse Mini-View to a compact Dynamic Pill when idle.
    pub mini_auto_collapse: bool,
    /// Domain automation rules overriding subfolder, concurrency, or HUD focus.
    pub site_rules: Vec<SiteRule>,
    /// Optional time window for queued downloads.
    pub schedule: ScheduleConfig,
    /// Speed limit that was active before Focus mode switched it on; restored when Focus ends.
    pub pre_focus_limit_bps: Option<u64>,
    /// Explicit Focus-mode state, kept separate from `global_speed_limit_bps` so picking the
    /// 2 MB/s preset by hand does not enter Focus (LG-R13-003). `Some(true/false)` once the user
    /// toggles Focus; `None` is a legacy config predating this field, where Focus is derived from
    /// the persisted limit/pre-Focus pair (see `effective_focus_active` in `ui`).
    #[serde(default)]
    pub focus_active: Option<bool>,
    /// Optional per-connection time budget in seconds (D-01). `None` (default)
    /// disables the cap so intentionally slow links and Focus Mode stay
    /// unaffected. `Some(0)` normalizes to `None`; non-zero values are clamped
    /// to `60..=86_400` (1 min .. 24 h).
    #[serde(default)]
    pub max_connection_secs: Option<u64>,
    /// Backup paths (`Path::display()` strings) of corrupt config/state files
    /// whose recovery notice the user dismissed (LG-R15-008). A notice shows
    /// only for backup paths not in this list.
    #[serde(default)]
    pub dismissed_corrupt_backups: Vec<String>,
    /// Corrupt-backup notices staged by a no-UI process (native-host
    /// registration) for the next GUI start to surface (LG-R15-008); drained
    /// into the app context at startup.
    #[serde(default)]
    pub pending_corrupt_notices: Vec<PendingCorruptNotice>,
    /// Unknown keys from a newer/other build, preserved verbatim on save
    /// instead of being silently dropped (downgrade data loss).
    #[serde(flatten)]
    pub extra: toml::Table,
    /// Transient: the file existed but could not be read (lock/symlink).
    /// Defaults are in memory, but `save_to` refuses to overwrite the
    /// unread original with them.
    #[serde(skip)]
    pub load_blocked: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: CONFIG_FORMAT_VERSION,
            download_dir: default_download_dir(),
            global_speed_limit_bps: 0,
            max_concurrent_downloads: 3,
            segments_per_download: 4,
            theme: ThemeMode::Dark,
            // Fresh installs quit on close; minimizing to the tray is an explicit
            // Settings choice, not a silent surprise on the first X click.
            close_behavior: CloseBehavior::Quit,
            extension_id: crate::io::native_host_reg::DEFAULT_EXTENSION_ID.to_string(),
            mini_window_pos: None,
            main_window_size: None,
            last_visible_mode: LastVisibleMode::Full,
            start_with_windows: false,
            start_minimized_to_tray: false,
            on_browser_download: BrowserDownloadBehavior::StayInTray,
            notify_on_complete: true,
            auto_clear_completed_on_exit: false,
            organize_by_file_type: false,
            accent: AccentColor::Sky,
            contrast: ContrastMode::Default,
            show_segment_progress: true,
            custom_accent_hex: None,
            custom_bg_hex: None,
            mini_opacity_pct: 75,
            mini_opacity_enabled: false,
            proxy_url: None,
            proxy_unseal_failed: false,
            proxy_sealed_blob_backup: None,
            sealed_v1: false,
            auto_extract_zip: false,
            recycle_archive_after_extract: false,
            write_zone_identifier: true,
            clipboard_monitor: true,
            mini_backdrop: MiniBackdrop::Mica,
            main_backdrop: MiniBackdrop::Mica,
            use_windows_accent: false,
            density: Density::Comfortable,
            mini_auto_collapse: true,
            site_rules: Vec::new(),
            schedule: ScheduleConfig::default(),
            pre_focus_limit_bps: None,
            focus_active: None,
            max_connection_secs: None,
            dismissed_corrupt_backups: Vec::new(),
            pending_corrupt_notices: Vec::new(),
            extra: toml::Table::new(),
            load_blocked: false,
        }
    }
}

/// Normalizes a proxy value for load. Bare `host:port` gains an `http://` scheme; an empty value
/// means "no proxy". Anything that cannot be parsed is returned as `Err` so the caller keeps the
/// original text and the engine blocks downloads instead of silently going direct.
///
/// Only HTTP CONNECT proxies are supported: reqwest is built without its `socks` feature, so a
/// SOCKS URL would otherwise be accepted here and then fail on every transfer at connect time.
pub(crate) fn normalize_proxy_url(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = Url::parse(&candidate).map_err(|e| format!("invalid proxy URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported proxy scheme '{}' (use http://host:port)",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none() {
        return Err("proxy URL has no host".to_string());
    }
    // LG-029: return the parser's canonical form. The raw candidate keeps
    // characters the URL parser strips (tab/CR/LF inside the authority).
    Ok(Some(parsed.to_string()))
}

/// True when a normalized proxy URL carries userinfo ('user[:pass]@host'), i.e. credentials
/// that must not sit in plaintext in 'config.toml' (LG-009).
fn proxy_url_has_userinfo(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| !u.username().is_empty() || u.password().is_some())
}

/// LG-R17-004: true when a *stored* proxy value is unsealed plaintext yet
/// credentialed (userinfo, or merely a raw `@` — the same predicate
/// `save_to` seals by, so an unparseable credentialed value kept verbatim
/// by `normalize` cannot slip past either check).
fn stored_proxy_is_plaintext_credentialed(raw: &str) -> bool {
    !raw.starts_with(crate::io::dpapi::SEALED_PREFIX)
        && (proxy_url_has_userinfo(raw) || raw.contains('@'))
}

/// LG-R18-006: parses a custom colour field, reformatting valid values to
/// `#RRGGBB` (unchanged semantics). An invalid value drops to `None` with a
/// diagnostic note — one per field actually dropped; `None` stays `None`.
fn normalize_custom_hex(field: &str, value: &Option<String>) -> Option<String> {
    let raw = value.as_deref()?;
    match parse_hex_rgb(raw) {
        Some(hex) => Some(format_hex_rgb(hex)),
        None => {
            let shown: String = raw.trim().chars().take(80).collect();
            crate::io::diag::note(&format!("dropped invalid {field} '{shown}' -> None"));
            None
        }
    }
}

impl Config {
    pub fn normalize(&mut self) {
        if self.config_version == 0 {
            self.config_version = CONFIG_FORMAT_VERSION;
        }
        // Pfad/Wert-Validierung: a malformed extension id (registry path
        // component!) falls back to the pinned default instead of being
        // persisted and later interpolated into a registry key.
        self.extension_id = self.extension_id.trim().to_string();
        if !crate::io::native_host_reg::validate_extension_id(&self.extension_id) {
            if !self.extension_id.is_empty() {
                crate::io::diag::note("dropped invalid extension_id; using the default");
            }
            self.extension_id = crate::io::native_host_reg::DEFAULT_EXTENSION_ID.to_string();
        }
        // LG-R18-006: every clamp/drop below leaves a diagnostic trail (one
        // note per field actually changed, old -> new), mirroring the
        // schedule reset above; values already in range stay note-free.
        {
            let clamped = self.max_concurrent_downloads.clamp(1, 6);
            if clamped != self.max_concurrent_downloads {
                crate::io::diag::note(&format!(
                    "clamped max_concurrent_downloads {} -> {clamped}",
                    self.max_concurrent_downloads
                ));
                self.max_concurrent_downloads = clamped;
            }
        }
        {
            let clamped = self.segments_per_download.clamp(1, 8);
            if clamped != self.segments_per_download {
                crate::io::diag::note(&format!(
                    "clamped segments_per_download {} -> {clamped}",
                    self.segments_per_download
                ));
                self.segments_per_download = clamped;
            }
        }
        {
            let clamped = self.mini_opacity_pct.clamp(35, 100);
            if clamped != self.mini_opacity_pct {
                crate::io::diag::note(&format!(
                    "clamped mini_opacity_pct {} -> {clamped}",
                    self.mini_opacity_pct
                ));
                self.mini_opacity_pct = clamped;
            }
        }
        // LG-R18-007: bound the persisted limit like the custom-speed UI
        // does (`0` = unlimited stays, tiny values rise to the floor,
        // oversized values cap at 1_000_000 MB/s in bps).
        if self.global_speed_limit_bps != 0 {
            let clamped = self
                .global_speed_limit_bps
                .clamp(MIN_GLOBAL_SPEED_LIMIT_BPS, MAX_GLOBAL_SPEED_LIMIT_BPS);
            if clamped != self.global_speed_limit_bps {
                crate::io::diag::note(&format!(
                    "clamped global_speed_limit_bps {} -> {clamped}",
                    self.global_speed_limit_bps
                ));
                self.global_speed_limit_bps = clamped;
            }
        }
        if let Some(secs) = self.max_connection_secs {
            if secs == 0 {
                crate::io::diag::note("normalized max_connection_secs 0 -> None");
                self.max_connection_secs = None;
            } else {
                let clamped = secs.clamp(MIN_MAX_CONNECTION_SECS, MAX_MAX_CONNECTION_SECS);
                if clamped != secs {
                    crate::io::diag::note(&format!(
                        "clamped max_connection_secs {secs} -> {clamped}"
                    ));
                    self.max_connection_secs = Some(clamped);
                }
            }
        }
        if let Some(size) = self.main_window_size {
            let clamped = size.clamped();
            if clamped != size {
                crate::io::diag::note(&format!(
                    "clamped main_window_size {}x{} -> {}x{}",
                    size.width, size.height, clamped.width, clamped.height
                ));
                self.main_window_size = Some(clamped);
            }
        }
        self.proxy_url = match self.proxy_url.as_deref() {
            None => None,
            Some(raw) => match normalize_proxy_url(raw) {
                Ok(value) => value,
                // Keep the invalid text so the app opens with a visible error and downloads stay
                // blocked instead of silently connecting directly.
                Err(_) => Some(raw.trim().to_string()),
            },
        };
        self.custom_accent_hex = normalize_custom_hex("custom_accent_hex", &self.custom_accent_hex);
        self.custom_bg_hex = normalize_custom_hex("custom_bg_hex", &self.custom_bg_hex);
        self.schedule.normalize();
        // LG-R16-009: cap before the normalize/dedup loop so a tampered config
        // with thousands of rules pays no per-rule domain normalization (IDNA)
        // for entries past the cap. For legitimate configs (valid, distinct
        // rules) the kept set is identical to capping after the loop.
        if self.site_rules.len() > MAX_SITE_RULES {
            let dropped = self.site_rules.len() - MAX_SITE_RULES;
            self.site_rules.truncate(MAX_SITE_RULES);
            crate::io::diag::note(&format!(
                "dropped {dropped} site rule(s) past the {MAX_SITE_RULES}-rule cap"
            ));
        }
        let mut seen_domains = std::collections::HashSet::new();
        let mut kept_rules = Vec::with_capacity(self.site_rules.len());
        for mut rule in self.site_rules.drain(..) {
            // Each dropped rule leaves a diagnostic trail (invalid or
            // duplicate); silently discarding it via `filter_map(...ok()? )`
            // hid why a configured rule stopped applying.
            let shown: String = rule.domain.trim().chars().take(80).collect();
            let dom = match normalize_site_domain(&rule.domain) {
                Ok(dom) => dom,
                Err(reason) => {
                    crate::io::diag::note(&format!(
                        "dropped site rule '{shown}': invalid domain ({reason})"
                    ));
                    continue;
                }
            };
            if !seen_domains.insert(dom.clone()) {
                crate::io::diag::note(&format!(
                    "dropped site rule '{shown}': duplicate domain '{}'",
                    dom
                ));
                continue;
            }
            rule.domain = dom;
            rule.subfolder = rule
                .subfolder
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .filter(|s| {
                    // No traversal/absolute/ADS subfolders persisted: the
                    // intake sanitizer would reject them at use time, but a
                    // stored escape must not survive normalization either.
                    s.len() <= 512
                        && !s.contains(':')
                        && !s.starts_with(['/', '\\'])
                        && !s.split(['/', '\\']).any(|part| part == "..")
                })
                .map(str::to_string);
            if let Some(c) = rule.max_connections {
                let clamped = c.clamp(1, 8);
                if clamped != c {
                    crate::io::diag::note(&format!(
                        "clamped max_connections for site rule '{}' {c} -> {clamped}",
                        rule.domain
                    ));
                    rule.max_connections = Some(clamped);
                }
            }
            kept_rules.push(rule);
        }
        self.site_rules = kept_rules;
        if self.download_dir.as_os_str().is_empty()
            || self.download_dir.to_string_lossy().len() > 1024
            // Download-folder semantics (UNC NAS folder allowed, verbatim/
            // device/root-relative/relative rejected) — deliberately not
            // the stricter row-target rule in `sanitize_loaded_item_paths`.
            || (cfg!(windows) && !parent_is_local_disk_path(&self.download_dir))
            || self
                .download_dir
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            crate::io::diag::note("reset invalid download_dir to the default");
            self.download_dir = default_download_dir();
        }
        if let Some(pos) = self.mini_window_pos
            && (pos.x.abs() > 100_000
                || pos.y.abs() > 100_000
                || pos.width.is_some_and(|w| !(80..=7680).contains(&w))
                || pos.height.is_some_and(|h| !(40..=4320).contains(&h)))
        {
            crate::io::diag::note("dropped implausible mini_window_pos");
            self.mini_window_pos = None;
        }
        if let Some(limit) = self.pre_focus_limit_bps
            && limit != 0
            && !(MIN_GLOBAL_SPEED_LIMIT_BPS..=MAX_GLOBAL_SPEED_LIMIT_BPS).contains(&limit)
        {
            self.pre_focus_limit_bps =
                Some(limit.clamp(MIN_GLOBAL_SPEED_LIMIT_BPS, MAX_GLOBAL_SPEED_LIMIT_BPS));
        }
        // Pending notices: dedup + cap like dismissed backups.
        {
            let mut seen = std::collections::HashSet::new();
            self.pending_corrupt_notices.retain(|notice| {
                !notice.backup_path.trim().is_empty()
                    && notice.backup_path.len() <= 1024
                    && matches!(notice.kind.as_str(), "config" | "state")
                    && seen.insert((notice.kind.clone(), notice.backup_path.clone()))
            });
            if self.pending_corrupt_notices.len() > MAX_PENDING_CORRUPT_NOTICES {
                let excess = self.pending_corrupt_notices.len() - MAX_PENDING_CORRUPT_NOTICES;
                self.pending_corrupt_notices.drain(..excess);
            }
        }
        // LG-R15-008 notices: drop empty/duplicate dismissal paths and cap
        // the list (oldest first-out), mirroring the site-rule hygiene above.
        {
            let mut seen = std::collections::HashSet::new();
            self.dismissed_corrupt_backups
                .retain(|p| !p.trim().is_empty() && seen.insert(p.clone()));
            if self.dismissed_corrupt_backups.len() > MAX_DISMISSED_CORRUPT_BACKUPS {
                let excess = self.dismissed_corrupt_backups.len() - MAX_DISMISSED_CORRUPT_BACKUPS;
                self.dismissed_corrupt_backups.drain(..excess);
            }
        }
    }

    /// Records `backup` as dismissed (LG-R15-008): the corrupt-backup notice
    /// for this exact path will not be shown again. Duplicate-safe and capped.
    pub fn dismiss_corrupt_backup(&mut self, backup: &Path) {
        let key = backup.display().to_string();
        if !self.dismissed_corrupt_backups.contains(&key) {
            self.dismissed_corrupt_backups.push(key);
        }
        if self.dismissed_corrupt_backups.len() > MAX_DISMISSED_CORRUPT_BACKUPS {
            let excess = self.dismissed_corrupt_backups.len() - MAX_DISMISSED_CORRUPT_BACKUPS;
            self.dismissed_corrupt_backups.drain(..excess);
        }
    }

    /// Whether the notice for `backup` was already dismissed (LG-R15-008).
    pub fn corrupt_backup_dismissed(&self, backup: &Path) -> bool {
        let key = backup.display().to_string();
        self.dismissed_corrupt_backups.iter().any(|p| p == &key)
    }

    /// Stages a corrupt-backup notice for the next GUI start (LG-R15-008;
    /// used by the no-UI native-host registration path). Duplicate-safe.
    pub fn queue_corrupt_notice(&mut self, kind: &str, backup: &Path) {
        let notice = PendingCorruptNotice {
            kind: kind.to_string(),
            backup_path: backup.display().to_string(),
        };
        if !self.pending_corrupt_notices.contains(&notice) {
            self.pending_corrupt_notices.push(notice);
        }
        if self.pending_corrupt_notices.len() > MAX_PENDING_CORRUPT_NOTICES {
            let excess = self.pending_corrupt_notices.len() - MAX_PENDING_CORRUPT_NOTICES;
            self.pending_corrupt_notices.drain(..excess);
        }
    }

    /// Drains staged corrupt-backup notices (LG-R15-008).
    pub fn take_pending_corrupt_notices(&mut self) -> Vec<PendingCorruptNotice> {
        std::mem::take(&mut self.pending_corrupt_notices)
    }

    pub fn load_from(path: &Path) -> Self {
        // LG-R13-010: the corruption notice is still logged loudly inside
        // the load (diag + stderr, see `backup_corrupt_file`); callers that
        // want to surface it themselves use `load_from_with_notice`.
        Self::load_from_inner(path).0
    }

    /// Like [`load_from`](Self::load_from), but also returns the backup
    /// path when the file existed yet was corrupt/unreadable and was moved
    /// aside as `<name>.corrupt` (LG-R13-010). `None` on a clean load and
    /// on first run (missing file). The caller (main) is expected to log
    /// the notice where a user will see it; the load itself already notes
    /// it loudly via diag/stderr, so this is a second, startup-visible
    /// surface, not the only one. No generic UI banner exists to raise
    /// here (the only banner is the power-countdown one), so log/diag is
    /// the honest minimum.
    pub fn load_from_with_notice(path: &Path) -> (Self, Option<PathBuf>) {
        Self::load_from_inner(path)
    }

    fn load_from_inner(path: &Path) -> (Self, Option<PathBuf>) {
        let (raw, mut notice, load_blocked) = read_text_or_preserve(path);
        let Some(raw) = raw else {
            let cfg = Self {
                load_blocked,
                ..Self::default()
            };
            return (cfg, notice.take());
        };

        let parsed = match toml::from_str::<Self>(&raw) {
            Ok(cfg) => Ok(cfg),
            Err(err) => {
                // Feldweises Retten: preserve the original as .corrupt,
                // then keep every field that individually parses.
                let backup = backup_corrupt_file(path, &err.to_string());
                notice = backup.or(notice.take());
                match salvage_toml::<Self>(&raw) {
                    Some((cfg, dropped)) => {
                        crate::io::diag::note(&format!(
                            "salvaged config field-wise; dropped broken field(s): {}",
                            dropped.join(", ")
                        ));
                        Ok(cfg)
                    }
                    None => Err(err),
                }
            }
        };
        match parsed {
            Ok(mut cfg) => {
                // LG-009: a proxy URL with userinfo is DPAPI-sealed at rest (see
                // 'save_to'); unseal before normalizing. A value sealed for another
                // user/machine is dropped instead of failing the whole load.
                if let Some(raw) = cfg.proxy_url.clone() {
                    // LG-R17-004: post-marker, a credentialed plaintext proxy can
                    // only be a hand edit/downgrade of a sealed file — treat it
                    // exactly like an unseal failure (drop + sentinel) instead of
                    // trusting it. Pre-marker legacy plaintext passes through the
                    // unsealer below and is sealed on the next save.
                    if cfg.sealed_v1 && stored_proxy_is_plaintext_credentialed(&raw) {
                        cfg.proxy_url = None;
                        cfg.proxy_unseal_failed = true;
                        // LG-R17-001+004 merge: the plaintext credential is
                        // DROPPED, not kept as `proxy_sealed_blob_backup`.
                        // Preserving it as the backup would let `save_to`
                        // write the plaintext back verbatim forever, defeating
                        // the marker; the user must reconfigure the proxy.
                        cfg.proxy_sealed_blob_backup = None;
                        crate::io::diag::note(
                            "dropped the plaintext credentialed proxy URL stored despite the sealed_v1 marker (hand-edited or downgraded config?); reconfigure the proxy so it can be sealed",
                        );
                    } else {
                        match crate::io::dpapi::unseal_from_storage(&raw) {
                            Ok(value) => {
                                cfg.proxy_url = value;
                                // Unsealed here (plaintext, or a blob that is
                                // valid again under this user/machine): a
                                // persisted sentinel from an earlier start under
                                // a different user must not keep blocking.
                                cfg.proxy_unseal_failed = false;
                                cfg.proxy_sealed_blob_backup = None;
                            }
                            Err(_) => {
                                cfg.proxy_url = None;
                                cfg.proxy_unseal_failed = true;
                                // Keep the sealed blob (LG-R17-001): `save_to`
                                // writes it back verbatim while the sentinel is
                                // active. ONLY for a genuine `dpapi1:` blob:
                                // `unseal_from_storage` returns `Ok` passthrough
                                // for every non-`dpapi1:` value (dpapi.rs), so
                                // this `Err` arm is unreachable for plaintext —
                                // the guard keeps that invariant explicit and
                                // guarantees no plaintext is ever backed up here.
                                cfg.proxy_sealed_blob_backup = raw
                                    .starts_with(crate::io::dpapi::SEALED_PREFIX)
                                    .then_some(raw);
                                crate::io::diag::note(
                                    "dropped the proxy URL sealed for a different Windows user or machine",
                                );
                            }
                        }
                    }
                }
                cfg.normalize();
                (cfg, notice.take())
            }
            Err(_) => (Self::default(), notice.take()),
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        if self.load_blocked {
            return Err(ConfigError::Fs(FsError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "config file could not be read at load; refusing to overwrite it with defaults",
                ),
            }));
        }
        let mut normalized = self.clone();
        normalized.normalize();
        normalized.config_version = normalized.config_version.max(CONFIG_FORMAT_VERSION);
        // LG-009: seal a proxy URL that carries credentials (userinfo) so the password
        // never sits in plaintext in 'config.toml'. In memory the value stays plaintext;
        // only the stored clone is sealed (same pattern as referrers in 'state.toml').
        // Also seal when the raw value merely contains '@': a credentialed but
        // unparseable proxy is kept verbatim by normalize() and must not slip
        // past sealing into plaintext storage.
        if normalized.proxy_unseal_failed && normalized.proxy_url.is_none() {
            // LG-R17-001: while the sentinel is active, write the original
            // sealed blob back verbatim instead of persisting `proxy_url =
            // None` (which destroyed the proxy credential on the first
            // unrelated save). The persisted `proxy_unseal_failed = true`
            // keeps downloads blocked on the next start regardless. With no
            // backup (blob already lost before this change) only the
            // sentinel persists — still blocked, never silently direct.
            // Guarded on `proxy_url.is_none()` so a reconfigured proxy set
            // in memory is never overwritten by the stale blob.
            normalized.proxy_url = normalized.proxy_sealed_blob_backup.clone();
        } else if let Some(proxy) = normalized.proxy_url.clone()
            && (proxy_url_has_userinfo(&proxy) || proxy.contains('@'))
        {
            normalized.proxy_url = Some(seal_proxy_for_save(
                &proxy,
                path,
                crate::io::dpapi::seal_for_storage,
            )?);
        }
        // LG-R17-004 save rule: any save that reaches encoding stamps the
        // migration marker on the stored clone (in-memory `self` is
        // untouched). A seal failure above aborts via `?` before this point,
        // so the marker is only persisted when no credentialed plaintext was
        // written — for a credentialed proxy that means the seal succeeded;
        // with no credentialed proxy there is nothing plaintext to protect
        // and the marker arms the downgrade check for future hand edits.
        normalized.sealed_v1 = true;
        let encoded = toml::to_string_pretty(&normalized)?;
        // Save-Größen-Guard: never write a file our own loader would
        // reject as oversized/corrupt on the next start.
        if encoded.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::Fs(FsError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "encoded config exceeds the size cap; refusing to write an unloadable file",
                ),
            }));
        }
        atomic_fs::write_atomic(path, encoded.as_bytes())?;
        Ok(())
    }
}

/// Enforces the persisted row/post-processing caps (LG-001): rows are newest-first,
/// so truncation drops the oldest tail. Returns the number of dropped rows.
fn apply_state_item_cap(state: &mut PersistedState, cap: usize) -> usize {
    let dropped = state.items.len().saturating_sub(cap);
    state.items.truncate(cap);
    state.post_processing.truncate(cap);
    dropped
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedState {
    #[serde(default)]
    pub state_version: u32,
    /// LG-R17-004 migration marker, state-file twin of `Config::sealed_v1`
    /// (see there for the full rule and the `.meta` out-of-scope note):
    /// absent/false = legacy file (plaintext referrers accepted, sealed on
    /// next save); `true` = plaintext referrers are dropped as downgrades.
    #[serde(default)]
    pub sealed_v1: bool,
    /// Migration marker for DPAPI-sealed row URLs (signed query tokens):
    /// absent/false = legacy file (plaintext URLs accepted, sealed on next
    /// save); `true` = a plaintext URL is a hand-downgrade and is dropped.
    /// Separate from `sealed_v1`, which predates URL sealing and is already
    /// set in files whose URLs are still plaintext.
    #[serde(default)]
    pub sealed_url_v1: bool,
    pub items: Vec<DownloadItem>,
    pub stats: PersistedStats,
    /// Rows to finish post-processing for at the next start.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub post_processing: Vec<PendingPostProcessing>,
    /// Unknown keys preserved verbatim on save (see `Config::extra`).
    #[serde(flatten)]
    pub extra: toml::Table,
    /// Transient unread-original guard (see `Config::load_blocked`).
    #[serde(skip)]
    pub load_blocked: bool,
}

/// Re-sanitize one loaded row's stored filename/target (LG-010): a tampered
/// state file must not resurrect a traversal leaf, a reserved device name,
/// or an ADS stream name. A legitimate custom download folder (absolute
/// parent, no `..`, already-safe leaf — including deduplicated names like
/// `file (1).zip`) is left 100% untouched; anything else with a valid
/// parent is rebuilt with its sanitized leaf, and rows without one are
/// reset under the default download directory.
/// Download-folder semantics: a folder the user picked may live on a NAS,
/// so a plain UNC parent (`\\nas\share\Downloads`) is usable alongside a
/// drive-letter parent. Verbatim (`\\?\`), device (`\\.\`) and
/// root-relative parents are never usable folder spellings.
fn parent_is_local_disk_path(parent: &Path) -> bool {
    let mut components = parent.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    match prefix.kind() {
        std::path::Prefix::Disk(_) | std::path::Prefix::UNC(..) => {
            matches!(components.next(), Some(Component::RootDir))
        }
        _ => false,
    }
}

/// RB-36 row-target semantics, deliberately stricter than the download
/// folder above: only a drive-letter absolute parent (`C:\...`) is
/// accepted from persisted state. UNC (`\\server\share\...`), verbatim
/// (`\\?\`), device (`\\.\`) and root-relative parents are untrusted: a
/// tampered `state.toml` must not resurrect a target on a share or under a
/// system path it can name, so such rows reset to the default download
/// directory like other hostile targets. (A UNC download *folder* chosen
/// in settings is unaffected — new rows are built under it at intake, only
/// a stored row parent is re-validated here.)
fn row_parent_is_trusted_disk_path(parent: &Path) -> bool {
    let mut components = parent.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    match prefix.kind() {
        std::path::Prefix::Disk(_) => matches!(components.next(), Some(Component::RootDir)),
        _ => false,
    }
}

/// Row-Plausibilität: implausible stored values degrade the row (clamp,
/// drop the bad field, or pause/fail it) instead of being trusted into
/// progress math, header sends, or resume decisions.
fn degrade_implausible_row(item: &mut DownloadItem) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if item.created_at_unix > now.saturating_add(86_400) {
        item.created_at_unix = now;
    }
    if let Some(total) = item.total_bytes
        && item.downloaded_bytes > total
    {
        item.downloaded_bytes = total;
        if matches!(
            item.status,
            DownloadStatus::Queued | DownloadStatus::Probing | DownloadStatus::Downloading
        ) {
            item.status = DownloadStatus::Paused;
        }
    }
    item.segment_progress.retain(|p| p.is_finite());
    item.segment_progress.truncate(8);
    for progress in &mut item.segment_progress {
        *progress = progress.clamp(0.0, 1.0);
    }
    if let Some(hash) = &item.expected_sha256
        && !(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        item.expected_sha256 = None;
        item.sha256_verified = None;
        item.sha256_error = Some("stored expected SHA-256 was invalid and was dropped".into());
    }
    for header in [
        &mut item.etag,
        &mut item.last_modified,
        &mut item.user_agent,
    ] {
        if header
            .as_deref()
            .is_some_and(|v| v.len() > 8192 || v.chars().any(|c| c.is_control()))
        {
            *header = None;
        }
    }
    let url_ok = item.url.len() <= 8192
        && Url::parse(&item.url)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
    if !url_ok && !matches!(item.status, DownloadStatus::Completed) {
        item.status = DownloadStatus::Failed {
            error: "stored download URL is invalid".to_string(),
        };
    }
}

fn sanitize_loaded_item_paths(item: &mut DownloadItem) {
    // Leaf from the raw string, not `Path::file_name`: the std parser reads
    // `a:stream.exe` as a drive-relative component and would silently drop
    // the ADS stem before sanitizing.
    // LG-R16-007: extract the leaf before touching `filename` so the common
    // case (leaf == filename) can reuse the single sanitize result below
    // instead of sanitizing the same string twice.
    let raw_leaf = item
        .target_path
        .to_string_lossy()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_string();
    let leaf_matches_filename = raw_leaf == item.filename;
    // Fast check: a provably-clean filename is already sanitized, so skip the
    // allocating sanitize pass entirely (conservative: any doubt sanitizes).
    if crate::core::filename::filename_needs_sanitize(&item.filename) {
        item.filename = crate::core::filename::sanitize_windows_filename(&item.filename);
    }
    let has_parent_dir = item
        .target_path
        .components()
        .any(|c| matches!(c, Component::ParentDir));
    let valid_parent = if has_parent_dir {
        None
    } else {
        item.target_path
            .parent()
            .filter(|p| p.is_absolute() && row_parent_is_trusted_disk_path(p))
            .map(Path::to_path_buf)
    };
    match valid_parent {
        Some(parent) if !raw_leaf.is_empty() => {
            // LG-R16-007: when the raw leaf is the (original) filename, the
            // sanitize result above is exactly `sanitize(raw_leaf)` (pure
            // function, same input) — reuse it. Otherwise fast-check the leaf
            // and only pay for the full sanitize when it is not provably clean.
            let safe_leaf = if leaf_matches_filename {
                item.filename.clone()
            } else if crate::core::filename::filename_needs_sanitize(&raw_leaf) {
                crate::core::filename::sanitize_windows_filename(&raw_leaf)
            } else {
                raw_leaf.clone()
            };
            if safe_leaf != raw_leaf {
                item.filename = safe_leaf.clone();
                item.target_path = parent.join(safe_leaf);
            }
        }
        _ => {
            item.target_path = default_download_dir().join(&item.filename);
        }
    }
}

impl PersistedState {
    pub fn load_from(path: &Path) -> Self {
        Self::load_from_with_unsealer(path, crate::io::dpapi::unseal_from_storage).0
    }

    /// Like [`load_from_with_notice`](Self::load_from_with_notice), but also returns the
    /// seal seed (LG-R15-003b): plaintext referrer -> the `dpapi1:` blob it was loaded
    /// from, for every referrer that was actually sealed at rest. The engine hands this
    /// to its `StatePersister` so the first save of the session reuses the loaded
    /// ciphertexts instead of paying one DPAPI seal per historical referrer. Plaintext
    /// (legacy) referrers are never seeded: their "blob" is the plaintext itself and
    /// the seal cache would otherwise persist it verbatim.
    pub fn load_from_with_notice_and_seal_seed(
        path: &Path,
    ) -> (Self, Option<PathBuf>, HashMap<String, String>) {
        Self::load_from_with_unsealer(path, crate::io::dpapi::unseal_from_storage)
    }

    /// Like [`load_from`](Self::load_from), but also returns the corruption
    /// backup path when the state file was corrupt/unreadable and moved
    /// aside (LG-R13-010; see `Config::load_from_with_notice`).
    pub fn load_from_with_notice(path: &Path) -> (Self, Option<PathBuf>) {
        let (state, notice, _seal_seed) =
            Self::load_from_with_unsealer(path, crate::io::dpapi::unseal_from_storage);
        (state, notice)
    }

    /// [`load_from`](Self::load_from) with an injectable unsealer so the per-blob dedup
    /// (P-07) is testable without real DPAPI.
    fn load_from_with_unsealer<F>(
        path: &Path,
        unseal: F,
    ) -> (Self, Option<PathBuf>, HashMap<String, String>)
    where
        F: Fn(&str) -> Result<Option<String>, String>,
    {
        let (raw, mut notice, load_blocked) = read_text_or_preserve(path);
        let Some(raw) = raw else {
            let state = Self {
                load_blocked,
                ..Self::default()
            };
            return (state, notice.take(), HashMap::new());
        };

        let parsed = match toml::from_str::<Self>(&raw) {
            Ok(state) => Ok(state),
            Err(err) => {
                let backup = backup_corrupt_file(path, &err.to_string());
                notice = backup.or(notice.take());
                match salvage_toml::<Self>(&raw) {
                    Some((state, dropped)) => {
                        crate::io::diag::note(&format!(
                            "salvaged state field-wise; dropped broken field(s): {}",
                            dropped.join(", ")
                        ));
                        Ok(state)
                    }
                    None => Err(err),
                }
            }
        };
        match parsed {
            Ok(mut state) => {
                // LG-R15-003a: enforce the row cap before the sanitize/unseal loop so
                // dropped (oldest-tail) rows cost no unseal RPCs and no sanitize work.
                // The drop itself (newest-first truncation) is unchanged.
                let dropped = apply_state_item_cap(&mut state, MAX_STATE_ITEMS);
                if dropped > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {dropped} oldest download row(s) past the {MAX_STATE_ITEMS}-row cap"
                    ));
                }
                // DPAPI-sealed referrers (state files written by current builds) are
                // unsealed here; plaintext referrers from older files pass through
                // (migration), and values sealed for another user/machine are dropped
                // with one log line instead of failing the whole load. Identical stored
                // blobs are unsealed once (P-07): every DPAPI call is an LSASS RPC.
                let mut unseal_failures = 0u32;
                // LG-R17-004: hoisted before the `&mut state.items` loop.
                let sealed_v1_marker = state.sealed_v1;
                let sealed_url_v1_marker = state.sealed_url_v1;
                let mut plaintext_post_marker = 0u32;
                let mut plaintext_url_post_marker = 0u32;
                let mut url_unseal_failures = 0u32;
                let mut unseal_cache: HashMap<String, (Option<String>, bool)> = HashMap::new();
                // LG-R15-003c: pending ids built once, consulted per Finalizing row
                // below instead of an O(pending) scan per row.
                // LG-R16-008: the set is only consulted when a Finalizing row is
                // synthesized below, so skip building it (hash + alloc per pending
                // entry) when no such row exists.
                let needs_pending_ids = state
                    .items
                    .iter()
                    .any(|i| matches!(i.status, DownloadStatus::Finalizing));
                let mut pending_ids: std::collections::HashSet<_> = if needs_pending_ids {
                    state.post_processing.iter().map(|p| p.id).collect()
                } else {
                    std::collections::HashSet::new()
                };
                for item in &mut state.items {
                    // Credentials are memory-only: a legacy or hand-planted
                    // `cookies`/`url_auth_header` key in state.toml must never
                    // resurrect them at load (they would be sent on resume).
                    // Only the `had_*` markers survive — upgraded when a
                    // legacy file carried the credential without the marker,
                    // so resume still fails cleanly instead of probing
                    // unauthenticated.
                    // LG-R22: an empty/whitespace legacy value is no
                    // credential (intake filters those out); upgrading
                    // the marker for it would block resume forever with
                    // "login cookies expired" for a public download.
                    item.had_cookies |= item
                        .cookies
                        .take()
                        .is_some_and(|value| !value.trim().is_empty());
                    item.had_url_auth |= item
                        .url_auth_header
                        .take()
                        .is_some_and(|value| !value.trim().is_empty());
                    if !item.url.is_empty() {
                        if sealed_url_v1_marker
                            && !item.url.starts_with(crate::io::dpapi::SEALED_PREFIX)
                        {
                            plaintext_url_post_marker += 1;
                            item.url.clear();
                        } else if item.url.starts_with(crate::io::dpapi::SEALED_PREFIX) {
                            let stored = item.url.clone();
                            let (decoded, failed) = if let Some(cached) = unseal_cache.get(&stored)
                            {
                                cached.clone()
                            } else {
                                let entry = match unseal(stored.as_str()) {
                                    Ok(value) => (value, false),
                                    Err(_) => (None, true),
                                };
                                unseal_cache.insert(stored, entry.clone());
                                entry
                            };
                            if failed {
                                url_unseal_failures += 1;
                            }
                            item.url = decoded.unwrap_or_default();
                        }
                        // Pre-marker plaintext URLs migrate: accepted here,
                        // sealed on the next save.
                    }
                    if let Some(referrer) = &item.referrer {
                        // LG-R17-004: post-marker plaintext referrers are a
                        // hand-downgrade of a sealed file — drop like an unseal
                        // failure, without trusting/passing them through the
                        // unsealer. Empty referrers carry no credential and keep
                        // the legacy passthrough. Pre-marker plaintext migrates.
                        if sealed_v1_marker
                            && !referrer.is_empty()
                            && !referrer.starts_with(crate::io::dpapi::SEALED_PREFIX)
                        {
                            plaintext_post_marker += 1;
                            item.referrer = None;
                        } else {
                            let (decoded, failed) = if let Some(cached) = unseal_cache.get(referrer)
                            {
                                cached.clone()
                            } else {
                                let entry = match unseal(referrer.as_str()) {
                                    Ok(value) => (value, false),
                                    Err(_) => (None, true),
                                };
                                unseal_cache.insert(referrer.clone(), entry.clone());
                                entry
                            };
                            if failed {
                                unseal_failures += 1;
                            }
                            item.referrer = decoded;
                        }
                    }
                    sanitize_loaded_item_paths(item);
                    degrade_implausible_row(item);
                    // Stored row error texts are display strings, not data:
                    // cap them so a tampered state cannot bloat every row.
                    for error in [&mut item.sha256_error, &mut item.extract_error] {
                        if let Some(text) = error
                            && text.chars().count() > 512
                        {
                            *text = text.chars().take(512).collect();
                        }
                    }
                    // Stored part/meta paths are never trusted: both are always
                    // derived from the target path at creation time, so re-derive
                    // them instead of letting a tampered state file point resume
                    // or removal at arbitrary files.
                    item.part_path = crate::core::filename::part_path_for(&item.target_path);
                    item.meta_path = crate::core::filename::meta_path_for(&item.target_path);
                    if matches!(
                        item.status,
                        DownloadStatus::Downloading
                            | DownloadStatus::Probing
                            | DownloadStatus::Queued
                    ) {
                        item.status = DownloadStatus::Paused;
                    }
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    // The final rename already happened, so only post-processing was cut off.
                    // Treating it as unfinished would download the file a second time.
                    if matches!(item.status, DownloadStatus::Finalizing) {
                        item.status = DownloadStatus::Completed;
                        item.eta_secs = Some(0);
                        if pending_ids.insert(item.id) {
                            state.post_processing.push(PendingPostProcessing {
                                id: item.id,
                                resumes: 0,
                                target_path: item.target_path.clone(),
                            });
                        }
                    }
                }
                // Pending post-processing entries follow the same rule: a
                // traversal target is dropped, and a surviving entry is
                // repointed at its row's sanitized target (LG-010).
                state.post_processing.retain(|pending| {
                    !pending
                        .target_path
                        .components()
                        .any(|c| matches!(c, Component::ParentDir))
                });
                // LG-R15-003c: row targets indexed once by id (first occurrence wins,
                // matching the former `items.iter().find`) instead of a linear scan
                // per pending entry.
                // LG-R16-008: the index's only consumer is the pending-entry loop
                // below, so skip building it when there is nothing to repoint.
                if !state.post_processing.is_empty() {
                    let mut target_by_id: HashMap<_, PathBuf> = HashMap::new();
                    for item in &state.items {
                        target_by_id
                            .entry(item.id)
                            .or_insert_with(|| item.target_path.clone());
                    }
                    for pending in &mut state.post_processing {
                        if let Some(sanitized) = target_by_id.get(&pending.id) {
                            pending.target_path = sanitized.clone();
                        }
                    }
                }
                // Duplicate ids would make finish/cancel hit the wrong row;
                // corrupt state keeps the first occurrence of each id.
                let mut seen_ids = std::collections::HashSet::new();
                let items_before = state.items.len();
                state.items.retain(|item| seen_ids.insert(item.id));
                let duplicate_items = items_before - state.items.len();
                if duplicate_items > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {duplicate_items} duplicate download row(s) with repeated ids from persisted state"
                    ));
                }
                // Pending post-processing follows the same rule: one entry
                // per id, and only for a row that survived.
                let mut seen_pending = std::collections::HashSet::new();
                let pending_before = state.post_processing.len();
                state.post_processing.retain(|pending| {
                    seen_ids.contains(&pending.id) && seen_pending.insert(pending.id)
                });
                let dropped_pending = pending_before - state.post_processing.len();
                if dropped_pending > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {dropped_pending} duplicate/orphaned post-processing entr(ies) from persisted state"
                    ));
                }
                if unseal_failures > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {unseal_failures} sealed referrer(s) that could not be unsealed (different Windows user or machine?)"
                    ));
                }
                if url_unseal_failures > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {url_unseal_failures} sealed download URL(s) that could not be unsealed (different Windows user or machine?)"
                    ));
                }
                if plaintext_url_post_marker > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {plaintext_url_post_marker} plaintext download URL(s) stored despite the sealed_url_v1 marker (hand-edited or downgraded state file?)"
                    ));
                }
                if plaintext_post_marker > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {plaintext_post_marker} plaintext referrer(s) stored despite the sealed_v1 marker (hand-edited or downgraded state file?)"
                    ));
                }
                // LG-R15-003b: invert the successful unseals of genuinely sealed blobs
                // into a plaintext -> blob seal seed for the persister. Plaintext
                // passthrough entries (blob == plain, no `dpapi1:` prefix) are excluded:
                // seeding them would make the seal cache persist plaintext verbatim.
                // First blob wins when several blobs unseal to the same plaintext.
                let mut seal_seed: HashMap<String, String> = HashMap::new();
                for (blob, (plain, failed)) in &unseal_cache {
                    if *failed || !blob.starts_with(crate::io::dpapi::SEALED_PREFIX) {
                        continue;
                    }
                    if let Some(plain) = plain {
                        seal_seed
                            .entry(plain.clone())
                            .or_insert_with(|| blob.clone());
                    }
                }
                (state, notice.take(), seal_seed)
            }
            Err(_) => (Self::default(), notice.take(), HashMap::new()),
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        let mut cache = HashMap::new();
        self.save_to_with_sealer(path, &mut cache, crate::io::dpapi::seal_for_storage)
    }

    /// Like [`save_to`](Self::save_to), but reuses already-sealed referrer ciphertexts from
    /// `cache` (plaintext referrer -> `dpapi1:` blob) and records newly sealed ones there
    /// (P-07). The caller owns the cache for the session; [`seal_referrers_with_cache`] prunes
    /// entries that are no longer live and never caches a failed seal.
    pub(crate) fn save_to_with_seal_cache(
        &self,
        path: &Path,
        cache: &mut HashMap<String, String>,
    ) -> Result<(), ConfigError> {
        self.save_to_with_sealer(path, cache, crate::io::dpapi::seal_for_storage)
    }

    /// [`save_to_with_seal_cache`](Self::save_to_with_seal_cache) with an injectable sealer so
    /// the cache reuse is testable without real DPAPI.
    fn save_to_with_sealer<F>(
        &self,
        path: &Path,
        cache: &mut HashMap<String, String>,
        seal: F,
    ) -> Result<(), ConfigError>
    where
        F: Fn(&str) -> Result<String, String>,
    {
        if self.load_blocked {
            return Err(ConfigError::Fs(FsError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "state file could not be read at load; refusing to overwrite it with defaults",
                ),
            }));
        }
        // DPAPI-seal referrers on a clone so the in-memory state (and the caller's copy)
        // always carries plaintext; only the bytes on disk are sealed.
        let mut sealed = self.clone();
        sealed.state_version = sealed.state_version.max(STATE_FORMAT_VERSION);
        // Save-side defense in depth for the LG-001 intake cap: a state file can
        // never exceed the row/pending caps on disk even if a caller bypassed intake.
        apply_state_item_cap(&mut sealed, MAX_STATE_ITEMS);
        clamp_state_u64s_for_toml(&mut sealed);
        seal_referrers_with_cache(&mut sealed.items, cache, seal);
        // LG-R17-004 save rule (mirror of `Config::save_to`): this save ran
        // the sealing pass — referrers are sealed or dropped on failure,
        // never written plaintext — so stamp the marker on the stored clone.
        // Unconditional (even with no referrers) to arm the downgrade check
        // for future hand edits; in-memory `self` is untouched.
        sealed.sealed_v1 = true;
        sealed.sealed_url_v1 = true;
        let encoded = toml::to_string_pretty(&sealed)?;
        if encoded.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::Fs(FsError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "encoded state exceeds the size cap; refusing to write an unloadable file",
                ),
            }));
        }
        atomic_fs::write_atomic(path, encoded.as_bytes())?;
        Ok(())
    }
}

/// TOML integers are `i64`, so an implausible in-memory `u64` above
/// `i64::MAX` (e.g. a `created_at_unix` of `u64::MAX`) would make the whole
/// state save fail with a serialization `OutOfRange` error and lose every
/// row. Clamp such values on the stored clone instead: the clamped value
/// is still implausible, so `degrade_implausible_row` degrades it on the
/// next load exactly as before.
fn clamp_state_u64s_for_toml(state: &mut PersistedState) {
    const MAX: u64 = i64::MAX as u64;
    for item in &mut state.items {
        item.id.0 = item.id.0.min(MAX);
        item.total_bytes = item.total_bytes.map(|v| v.min(MAX));
        item.downloaded_bytes = item.downloaded_bytes.min(MAX);
        item.speed_bps = item.speed_bps.min(MAX);
        item.eta_secs = item.eta_secs.map(|v| v.min(MAX));
        item.created_at_unix = item.created_at_unix.min(MAX);
    }
    for pending in &mut state.post_processing {
        pending.id.0 = pending.id.0.min(MAX);
    }
    state.stats.total_bytes_downloaded = state.stats.total_bytes_downloaded.min(MAX);
    state.stats.total_completed_count = state.stats.total_completed_count.min(MAX);
    state.stats.peak_speed_bps = state.stats.peak_speed_bps.min(MAX);
}

/// Seals a credentialed proxy URL for storage. A sealing failure aborts
/// the save: the credentialed value must never land in `config.toml` in
/// plaintext (PRIVACY.md promises sealed-at-rest). The seal fn is a
/// parameter so the abort path is unit-testable (AR-009).
fn seal_proxy_for_save<F>(proxy: &str, path: &Path, seal: F) -> Result<String, ConfigError>
where
    F: FnOnce(&str) -> Result<String, String>,
{
    seal(proxy).map_err(|_| {
        ConfigError::Fs(FsError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other(
                "DPAPI sealing failed for the credentialed proxy URL; \
                 refusing to store it unsealed",
            ),
        })
    })
}

/// Test seam: seals with a throwaway cache (the production path uses
/// [`seal_referrers_with_cache`] through [`PersistedState::save_to_with_seal_cache`]).
#[cfg(test)]
fn seal_referrers_with<F>(items: &mut [DownloadItem], seal: F)
where
    F: Fn(&str) -> Result<String, String>,
{
    let mut cache = HashMap::new();
    let _ = seal_referrers_with_cache(items, &mut cache, seal);
}

/// Seals every non-empty referrer for storage (DPAPI, current user), reusing ciphertexts from
/// `cache` (plaintext -> `dpapi1:` blob) and recording newly sealed ones there (P-07). A sealing
/// failure drops that referrer for this save (reported once) and is never cached, so a later
/// save retries; the download row survives, but a token-bearing referrer is never persisted in
/// plaintext (PRIVACY.md: sealed at rest). Entries for referrers no longer present are pruned so
/// the cache stays bounded to the live history. Returns the number of failed referrers.
fn seal_referrers_with_cache<F>(
    items: &mut [DownloadItem],
    cache: &mut HashMap<String, String>,
    seal: F,
) -> u32
where
    F: Fn(&str) -> Result<String, String>,
{
    let present: std::collections::HashSet<String> = items
        .iter()
        .flat_map(|item| {
            [
                item.referrer.clone(),
                (!item.url.is_empty()).then(|| item.url.clone()),
            ]
        })
        .flatten()
        .collect();
    let mut failures = 0u32;
    for item in items.iter_mut() {
        // Row URLs carry signed query tokens exactly like referrers, so
        // they are sealed the same way; a sealing failure drops the URL
        // for this save instead of persisting the token in plaintext.
        if !item.url.is_empty() {
            if let Some(sealed) = cache.get(&item.url) {
                item.url = sealed.clone();
            } else {
                let plain = item.url.clone();
                match seal(&plain) {
                    Ok(sealed) => {
                        cache.insert(plain, sealed.clone());
                        item.url = sealed;
                    }
                    Err(_) => {
                        item.url.clear();
                        failures += 1;
                    }
                }
            }
        }
    }
    for item in items {
        let Some(referrer) = item.referrer.clone() else {
            continue;
        };
        if let Some(sealed) = cache.get(&referrer) {
            item.referrer = Some(sealed.clone());
            continue;
        }
        match seal(&referrer) {
            Ok(sealed) => {
                cache.insert(referrer, sealed.clone());
                item.referrer = Some(sealed);
            }
            Err(_) => {
                item.referrer = None;
                failures += 1;
            }
        }
    }
    cache.retain(|plain, _| present.contains(plain));
    if failures > 0 {
        crate::io::diag::note(&format!(
            "DPAPI sealing failed for {failures} referrer/URL value(s); dropped instead of stored unsealed"
        ));
    }
    failures
}

/// One short retry covers the AV/indexer lock case; the former 10 x 500 ms could hold every
/// start for five seconds (P3-9).
const READ_ATTEMPTS: u32 = 2;
/// A config/state file beyond this size is treated as corrupt instead of being
/// loaded whole: real files are a few hundred KiB at most.
const MAX_CONFIG_BYTES: usize = 16 * 1024 * 1024;
const READ_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Reads a config/state file as UTF-8 text without following a symlink/
/// junction (handle-bound no-reparse open). Returns `(text, backup,
/// load_blocked)`:
/// - missing file: `(None, None, false)` — first run, defaults may save.
/// - corrupt/oversized/non-UTF8: `(None, backup, false)` — moved aside.
/// - transient lock, symlink, directory, other read error:
///   `(None, None, true)` — defaults in memory, but saving over the
///   unread original is refused (`load_blocked`), so a momentary AV lock
///   can never reset the user's config/state to defaults.
fn read_text_or_preserve(path: &Path) -> (Option<String>, Option<PathBuf>, bool) {
    if path.is_dir() {
        crate::io::diag::note(&format!(
            "{} is a directory, not a config/state file; leaving it untouched and blocking saves over it",
            path.display()
        ));
        return (None, None, true);
    }
    for attempt in 1..=READ_ATTEMPTS {
        match atomic_fs::read_capped_checked(path, MAX_CONFIG_BYTES) {
            Ok(None) => return (None, None, false),
            Ok(Some(bytes)) => match String::from_utf8(bytes) {
                Ok(text) => return (Some(text), None, false),
                Err(_) => {
                    let backup = backup_corrupt_file(path, "file is not valid UTF-8");
                    return (None, backup, false);
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                let backup = backup_corrupt_file(path, "file exceeds the size cap");
                return (None, backup, false);
            }
            Err(err) => {
                if attempt < READ_ATTEMPTS && is_retryable_read_error(&err) {
                    crate::io::diag::note(&format!(
                        "{} is temporarily unreadable ({err}); retrying once",
                        path.display()
                    ));
                    std::thread::sleep(READ_RETRY_DELAY);
                    continue;
                }
                // Symlink/junction, persistent lock, permission: never
                // follow, never move, never overwrite with defaults.
                let msg = format!(
                    "cannot read {}: {}; keeping defaults in memory and refusing to overwrite the unread file",
                    path.display(),
                    redact_log_text(&err.to_string())
                );
                eprintln!("[leanget] {msg}");
                crate::io::diag::note(&msg);
                return (None, None, true);
            }
        }
    }
    (None, None, true)
}

/// Feldweises Retten: when the whole-file TOML parse fails (one field with
/// a wrong type from a hand edit or a newer build), keep every top-level
/// field that individually deserializes, salvage array elements and nested
/// table fields one by one, and drop only the broken remainder. Returns
/// the salvaged value plus the dropped key names for the diagnostic log.
fn salvage_toml<T>(raw: &str) -> Option<(T, Vec<String>)>
where
    T: serde::de::DeserializeOwned + Serialize + Default,
{
    let table: toml::Table = toml::from_str(raw).ok()?;
    let mut result = match toml::Value::try_from(T::default()).ok()? {
        toml::Value::Table(table) => table,
        _ => return None,
    };
    let mut dropped = Vec::new();
    for (key, value) in table {
        match salvage_value::<T>(&key, value) {
            Some(value) => {
                result.insert(key, value);
            }
            None => dropped.push(key),
        }
    }
    let value = T::deserialize(toml::Value::Table(result)).ok()?;
    Some((value, dropped))
}

fn salvage_value<T>(key: &str, value: toml::Value) -> Option<toml::Value>
where
    T: serde::de::DeserializeOwned,
{
    let mut single = toml::Table::new();
    single.insert(key.to_string(), value.clone());
    if T::deserialize(toml::Value::Table(single)).is_ok() {
        return Some(value);
    }
    match value {
        toml::Value::Array(items) => {
            let kept: Vec<toml::Value> = items
                .into_iter()
                .filter(|item| {
                    let mut single = toml::Table::new();
                    single.insert(key.to_string(), toml::Value::Array(vec![item.clone()]));
                    T::deserialize(toml::Value::Table(single)).is_ok()
                })
                .collect();
            (!kept.is_empty()).then_some(toml::Value::Array(kept))
        }
        toml::Value::Table(fields) => {
            let mut kept = toml::Table::new();
            for (sub_key, sub_value) in fields {
                let mut inner = toml::Table::new();
                inner.insert(sub_key.clone(), sub_value.clone());
                let mut single = toml::Table::new();
                single.insert(key.to_string(), toml::Value::Table(inner));
                if T::deserialize(toml::Value::Table(single)).is_ok() {
                    kept.insert(sub_key, sub_value);
                }
            }
            (!kept.is_empty()).then_some(toml::Value::Table(kept))
        }
        _ => None,
    }
}

/// Sharing/lock/permission failures are commonly transient on Windows (AV scanners, indexers,
/// backup agents). Structural errors such as "is a directory" are not worth retrying.
fn is_retryable_read_error(err: &std::io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::Interrupted
    ) || matches!(
        err.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION) | Some(ERROR_LOCK_VIOLATION)
    )
}

/// Moves `path` aside as `<name>.corrupt`, `<name>.corrupt.1`, ... without ever replacing an
/// earlier backup. Returns the backup path on success (LG-R13-010) so the
/// caller can surface it; `None` when no backup could be made (the original
/// then stays where it is and the next save may overwrite it — also logged
/// loudly). Every outcome is logged loudly (diag log + stderr) naming the
/// backup path: previously a successful backup was silent and the next
/// save overwrote the original with no trace beyond the `.corrupt` file.
fn backup_corrupt_file(path: &Path, reason: &str) -> Option<PathBuf> {
    let reason = redact_log_text(reason);
    // Identity first: never move a directory, symlink, or junction, and
    // verify after the move that the backup is the file we judged corrupt
    // (a swap between read and rename must not exile a foreign file).
    let Some(source_identity) = atomic_fs::path_identity_no_reparse(path) else {
        let msg = format!(
            "ERROR: {} is not a regular file; corrupt backup skipped, left in place ({reason})",
            path.display()
        );
        eprintln!("[leanget] {msg}");
        crate::io::diag::note(&msg);
        return None;
    };
    if path.is_dir() {
        return None;
    }
    let base = path.with_extension("toml.corrupt");
    // Claim the candidate name exclusively (create_new placeholder) so a
    // racing process cannot plant a symlink/file there between the
    // existence check and the rename; Windows rename replaces the
    // placeholder, and the identity check below proves what landed.
    let mut claimed: Option<(PathBuf, fs::File)> = None;
    for n in 0..=999u32 {
        let candidate = if n == 0 {
            base.clone()
        } else {
            let mut name = base.as_os_str().to_owned();
            name.push(format!(".{n}"));
            PathBuf::from(name)
        };
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                claimed = Some((candidate, file));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    let Some((candidate, placeholder)) = claimed else {
        let msg = format!(
            "ERROR: cannot claim a backup name next to {}; corrupt file left in place ({reason})",
            path.display()
        );
        eprintln!("[leanget] {msg}");
        crate::io::diag::note(&msg);
        return None;
    };
    let placeholder_identity = atomic_fs::path_identity_no_reparse(&candidate);
    drop(placeholder);
    match fs::rename(path, &candidate) {
        Ok(()) => {
            if atomic_fs::path_identity_no_reparse(&candidate) == Some(source_identity) {
                note_corruption_backup(path, &candidate, &reason);
                Some(candidate)
            } else {
                let msg = format!(
                    "ERROR: {} changed identity during corrupt backup to {}; not treating it as the backup ({reason})",
                    path.display(),
                    candidate.display()
                );
                eprintln!("[leanget] {msg}");
                crate::io::diag::note(&msg);
                None
            }
        }
        Err(err) => {
            eprintln!(
                "[leanget] cannot move {} to {}: {}; trying to copy it instead",
                path.display(),
                candidate.display(),
                redact_log_text(&err.to_string())
            );
            // Copy into the claimed placeholder through its handle: bounded
            // no-reparse read, sync before reporting success, and identity-
            // checked removal of the partial copy on failure.
            let copy_result = (|| -> std::io::Result<()> {
                use std::io::Write;
                if atomic_fs::path_identity_no_reparse(&candidate) != placeholder_identity {
                    return Err(std::io::Error::other("backup placeholder was swapped"));
                }
                let bytes = atomic_fs::read_capped_checked(path, MAX_CONFIG_BYTES)?
                    .ok_or_else(|| std::io::Error::other("source vanished"))?;
                let mut dst = fs::OpenOptions::new().write(true).open(&candidate)?;
                dst.write_all(&bytes)?;
                dst.sync_data()
            })();
            match copy_result {
                Ok(()) => {
                    note_corruption_backup(path, &candidate, &reason);
                    Some(candidate)
                }
                Err(copy_err) => {
                    if let Some(identity) = placeholder_identity {
                        let _ = atomic_fs::delete_path_if_identity(&candidate, identity);
                    }
                    let msg = format!(
                        "ERROR: cannot back up corrupt {} to {}: {}; original left in place ({reason})",
                        path.display(),
                        candidate.display(),
                        redact_log_text(&copy_err.to_string())
                    );
                    eprintln!("[leanget] {msg}");
                    crate::io::diag::note(&msg);
                    None
                }
            }
        }
    }
}

/// Loud corruption notice (LG-R13-010): diag log line + stderr line naming
/// the backup path and the fact that defaults were loaded and the next
/// save will write a fresh `path`. Visible in `leanget.log`/console; there
/// is no generic UI banner to raise this from the load path.
fn note_corruption_backup(path: &Path, backup: &Path, reason: &str) {
    let msg = corruption_backup_message(path, backup, reason);
    eprintln!("[leanget] {msg}");
    crate::io::diag::note(&msg);
}

/// Pure composed-message builder for [`note_corruption_backup`] (LG-R15-002 seam): the
/// reason is redacted here as well as on entry to `backup_corrupt_file`, so no caller can
/// put a raw token or URL userinfo into the stderr/diag copies of this notice.
fn corruption_backup_message(path: &Path, backup: &Path, reason: &str) -> String {
    let reason = redact_log_text(reason);
    format!(
        "ERROR: corrupt file {} ({reason}) was backed up to {}; loaded defaults instead \u{2014} the next save will write a fresh {}",
        path.display(),
        backup.display(),
        path.display()
    )
}

/// Returns true when Portable Mode is activated (`portable.flag` or `leanget.portable` beside exe).
pub fn is_portable_mode() -> bool {
    // P-08: resolved once. Portable Mode is a startup property (the flag sits beside the exe);
    // every call used to pay current_exe() plus two is_file() probes.
    static PORTABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PORTABLE.get_or_init(|| {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        exe_dir.as_deref().is_some_and(|dir| {
            dir.join("portable.flag").is_file() || dir.join("leanget.portable").is_file()
        })
    })
}

pub fn resolve_app_data_dir(
    exe_dir: Option<&Path>,
    appdata: Option<&OsStr>,
    userprofile: Option<&OsStr>,
) -> PathBuf {
    if let Some(dir) = exe_dir
        && (dir.join("portable.flag").is_file() || dir.join("leanget.portable").is_file())
    {
        return dir.join("data");
    }
    // Env values are only trusted when absolute and non-empty: a relative
    // or empty APPDATA/USERPROFILE (broken launcher environment) would
    // otherwise scatter the profile under the current working directory.
    if let Some(appdata) = appdata.filter(|v| Path::new(v).is_absolute()) {
        return PathBuf::from(appdata).join("LeanGet");
    }
    if let Some(profile) = userprofile.filter(|v| Path::new(v).is_absolute()) {
        return PathBuf::from(profile).join(".leanget");
    }
    PathBuf::from(".leanget")
}

/// Warns when the resolved profile differs from another existing profile
/// (portable flag added/removed): settings did not vanish, they are in the
/// other directory. Pure for testability; `app_data_dir` logs it once.
pub fn profile_switch_warning(
    exe_dir: Option<&Path>,
    appdata: Option<&OsStr>,
    resolved: &Path,
) -> Option<String> {
    let portable_data = exe_dir.map(|dir| dir.join("data"));
    let roaming = appdata
        .filter(|v| Path::new(v).is_absolute())
        .map(|v| PathBuf::from(v).join("LeanGet"));
    for other in [portable_data, roaming].into_iter().flatten() {
        if other != resolved && other.join("config.toml").is_file() {
            return Some(format!(
                "using profile {}; another LeanGet profile with settings exists at {} (portable flag added or removed?)",
                resolved.display(),
                other.display()
            ));
        }
    }
    None
}

pub fn app_data_dir() -> PathBuf {
    // P-08: resolved once (current_exe() + two is_file() probes + env lookups) instead of on
    // every diag note / path helper call along the startup path.
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    // The profile-switch warning must NOT be emitted inside DIR's
    // get_or_init closure: diag::note -> log_path -> app_data_dir would
    // re-enter DIR.get_or_init on the same thread and deadlock startup
    // whenever a roaming profile exists beside a portable one. Park the
    // warning here and emit it once after initialization completes.
    static PROFILE_WARNING: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    static PROFILE_WARNING_EMITTED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    let dir = DIR
        .get_or_init(|| {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf));
            let appdata = std::env::var_os("APPDATA");
            let resolved = resolve_app_data_dir(
                exe_dir.as_deref(),
                appdata.as_deref(),
                std::env::var_os("USERPROFILE").as_deref(),
            );
            if let Some(warning) =
                profile_switch_warning(exe_dir.as_deref(), appdata.as_deref(), &resolved)
            {
                let _ = PROFILE_WARNING.set(Some(warning));
            }
            resolved
        })
        .clone();
    if let Some(Some(warning)) = PROFILE_WARNING.get()
        && !PROFILE_WARNING_EMITTED.swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        crate::io::diag::note(warning);
        eprintln!("[leanget] {warning}");
    }
    dir
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("config.toml")
}

pub fn state_path() -> PathBuf {
    app_data_dir().join("state.toml")
}

/// Reads only `extension_id` from a config file, without normalizing, backing up or writing
/// anything. Installer hooks use it: they run unattended and must never touch user data.
pub fn peek_extension_id(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct ExtensionIdOnly {
        extension_id: Option<String>,
    }
    // Same cap as the real loader: a config with many site rules easily
    // exceeds 64 KiB, and peeking must not silently fall back to the
    // default id (registering the native host for the wrong extension).
    let raw = String::from_utf8(crate::io::atomic_fs::read_capped(path, MAX_CONFIG_BYTES)?).ok()?;
    let id = toml::from_str::<ExtensionIdOnly>(&raw).ok()?.extension_id?;
    let id = id.trim();
    crate::io::native_host_reg::validate_extension_id(id).then(|| id.to_string())
}

fn default_download_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| Path::new(v).is_absolute()) {
        let base = PathBuf::from(profile);
        let downloads = base.join("Downloads");
        if downloads.exists() {
            return downloads;
        }
        return base;
    }
    PathBuf::from(".")
}

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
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
    pub fn normalize(&mut self) {
        self.start_hour %= 24;
        self.end_hour %= 24;
    }

    /// Returns true if `hour` (`0..=23`) falls inside `[start_hour, end_hour)`.
    /// Supports both daytime windows (e.g. `9..17`) and overnight windows (e.g. `23..7`).
    pub fn is_active_at_hour(&self, hour: u8) -> bool {
        let h = hour % 24;
        if !self.enabled {
            return true;
        }
        if self.start_hour == self.end_hour {
            return true;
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
pub fn normalize_site_domain(raw: &str) -> Result<String, String> {
    const HINT: &str = "Enter a valid domain (e.g. github.com)";
    let domain = raw
        .trim()
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_ascii_lowercase();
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
    Ok(domain)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub download_dir: PathBuf,
    pub global_speed_limit_bps: u64,
    pub max_concurrent_downloads: usize,
    pub segments_per_download: u8,
    pub theme: ThemeMode,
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
    /// Transient (never persisted): the stored proxy was sealed for another
    /// Windows user/machine and had to be dropped at load. The engine turns
    /// this into a blocking sentinel so downloads do not silently go direct
    /// (bypassing an intended proxy = IP leak) until the user reconfigures.
    #[serde(skip)]
    pub proxy_unseal_failed: bool,
    /// Automatically extract supported archives (`.zip`, `.tar.gz`, `.tgz`, `.tar`) on completion.
    #[serde(alias = "auto_extract_archives")]
    pub auto_extract_zip: bool,
    /// Move the archive file to the Windows Recycle Bin after a successful auto-extraction.
    pub recycle_archive_after_extract: bool,
    /// Write Windows Mark-of-the-Web (`:Zone.Identifier`) NTFS stream on downloaded files.
    pub write_zone_identifier: bool,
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
}

impl Default for Config {
    fn default() -> Self {
        Self {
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
            auto_extract_zip: false,
            recycle_archive_after_extract: false,
            write_zone_identifier: true,
            mini_backdrop: MiniBackdrop::Mica,
            main_backdrop: MiniBackdrop::Mica,
            use_windows_accent: false,
            density: Density::Comfortable,
            mini_auto_collapse: true,
            site_rules: Vec::new(),
            schedule: ScheduleConfig::default(),
            pre_focus_limit_bps: None,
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
    Ok(Some(candidate))
}

/// True when a normalized proxy URL carries userinfo ('user[:pass]@host'), i.e. credentials
/// that must not sit in plaintext in 'config.toml' (LG-009).
fn proxy_url_has_userinfo(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| !u.username().is_empty() || u.password().is_some())
}

impl Config {
    pub fn normalize(&mut self) {
        if self.extension_id.trim().is_empty() {
            self.extension_id = crate::io::native_host_reg::DEFAULT_EXTENSION_ID.to_string();
        }
        self.max_concurrent_downloads = self.max_concurrent_downloads.clamp(1, 6);
        self.segments_per_download = self.segments_per_download.clamp(1, 8);
        self.mini_opacity_pct = self.mini_opacity_pct.clamp(35, 100);
        self.main_window_size = self.main_window_size.map(MainWindowSize::clamped);
        self.proxy_url = match self.proxy_url.as_deref() {
            None => None,
            Some(raw) => match normalize_proxy_url(raw) {
                Ok(value) => value,
                // Keep the invalid text so the app opens with a visible error and downloads stay
                // blocked instead of silently connecting directly.
                Err(_) => Some(raw.trim().to_string()),
            },
        };
        self.custom_accent_hex = self
            .custom_accent_hex
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(format_hex_rgb);
        self.custom_bg_hex = self
            .custom_bg_hex
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(format_hex_rgb);
        self.schedule.normalize();
        let mut seen_domains = std::collections::HashSet::new();
        self.site_rules = self
            .site_rules
            .drain(..)
            .filter_map(|mut rule| {
                let dom = normalize_site_domain(&rule.domain).ok()?;
                if !seen_domains.insert(dom.clone()) {
                    return None;
                }
                rule.domain = dom;
                rule.subfolder = rule
                    .subfolder
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                rule.max_connections = rule.max_connections.map(|c| c.clamp(1, 8));
                Some(rule)
            })
            .collect();
        if self.site_rules.len() > MAX_SITE_RULES {
            let dropped = self.site_rules.len() - MAX_SITE_RULES;
            self.site_rules.truncate(MAX_SITE_RULES);
            crate::io::diag::note(&format!(
                "dropped {dropped} site rule(s) past the {MAX_SITE_RULES}-rule cap"
            ));
        }
        if self.download_dir.as_os_str().is_empty() {
            self.download_dir = default_download_dir();
        }
    }

    pub fn load_from(path: &Path) -> Self {
        let Some(raw) = read_text_or_preserve(path) else {
            return Self::default();
        };

        match toml::from_str::<Self>(&raw) {
            Ok(mut cfg) => {
                // LG-009: a proxy URL with userinfo is DPAPI-sealed at rest (see
                // 'save_to'); unseal before normalizing. A value sealed for another
                // user/machine is dropped instead of failing the whole load.
                if let Some(raw) = cfg.proxy_url.clone() {
                    match crate::io::dpapi::unseal_from_storage(&raw) {
                        Ok(value) => cfg.proxy_url = value,
                        Err(_) => {
                            cfg.proxy_url = None;
                            cfg.proxy_unseal_failed = true;
                            crate::io::diag::note(
                                "dropped the proxy URL sealed for a different Windows user or machine",
                            );
                        }
                    }
                }
                cfg.normalize();
                cfg
            }
            Err(_) => {
                backup_corrupt_file(path);
                Self::default()
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize();
        // LG-009: seal a proxy URL that carries credentials (userinfo) so the password
        // never sits in plaintext in 'config.toml'. In memory the value stays plaintext;
        // only the stored clone is sealed (same pattern as referrers in 'state.toml').
        // Also seal when the raw value merely contains '@': a credentialed but
        // unparseable proxy is kept verbatim by normalize() and must not slip
        // past sealing into plaintext storage.
        if let Some(proxy) = normalized.proxy_url.clone()
            && (proxy_url_has_userinfo(&proxy) || proxy.contains('@'))
        {
            normalized.proxy_url = Some(seal_proxy_for_save(
                &proxy,
                path,
                crate::io::dpapi::seal_for_storage,
            )?);
        }
        let encoded = toml::to_string_pretty(&normalized)?;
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
    pub items: Vec<DownloadItem>,
    pub stats: PersistedStats,
    /// Rows to finish post-processing for at the next start.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub post_processing: Vec<PendingPostProcessing>,
}

/// Re-sanitize one loaded row's stored filename/target (LG-010): a tampered
/// state file must not resurrect a traversal leaf, a reserved device name,
/// or an ADS stream name. A legitimate custom download folder (absolute
/// parent, no `..`, already-safe leaf — including deduplicated names like
/// `file (1).zip`) is left 100% untouched; anything else with a valid
/// parent is rebuilt with its sanitized leaf, and rows without one are
/// reset under the default download directory.
/// RB-36: only a drive-letter absolute parent (`C:\...`) is accepted from persisted state.
/// UNC/network shares, verbatim/device paths and root-relative forms are not trusted: a
/// tampered `state.toml` must not make startup probe `\\share\...` or write under a system
/// path it can name.
fn parent_is_local_disk_path(parent: &Path) -> bool {
    let mut components = parent.components();
    matches!(
        components.next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    ) && matches!(components.next(), Some(Component::RootDir))
}

fn sanitize_loaded_item_paths(item: &mut DownloadItem) {
    item.filename = crate::core::filename::sanitize_windows_filename(&item.filename);
    let has_parent_dir = item
        .target_path
        .components()
        .any(|c| matches!(c, Component::ParentDir));
    // Leaf from the raw string, not `Path::file_name`: the std parser reads
    // `a:stream.exe` as a drive-relative component and would silently drop
    // the ADS stem before sanitizing.
    let raw_leaf = item
        .target_path
        .to_string_lossy()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_string();
    let valid_parent = if has_parent_dir {
        None
    } else {
        item.target_path
            .parent()
            .filter(|p| p.is_absolute() && parent_is_local_disk_path(p))
            .map(Path::to_path_buf)
    };
    match valid_parent {
        Some(parent) if !raw_leaf.is_empty() => {
            let safe_leaf = crate::core::filename::sanitize_windows_filename(&raw_leaf);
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
        Self::load_from_with_unsealer(path, crate::io::dpapi::unseal_from_storage)
    }

    /// [`load_from`](Self::load_from) with an injectable unsealer so the per-blob dedup
    /// (P-07) is testable without real DPAPI.
    fn load_from_with_unsealer<F>(path: &Path, unseal: F) -> Self
    where
        F: Fn(&str) -> Result<Option<String>, String>,
    {
        let Some(raw) = read_text_or_preserve(path) else {
            return Self::default();
        };

        match toml::from_str::<Self>(&raw) {
            Ok(mut state) => {
                // DPAPI-sealed referrers (state files written by current builds) are
                // unsealed here; plaintext referrers from older files pass through
                // (migration), and values sealed for another user/machine are dropped
                // with one log line instead of failing the whole load. Identical stored
                // blobs are unsealed once (P-07): every DPAPI call is an LSASS RPC.
                let mut unseal_failures = 0u32;
                let mut unseal_cache: HashMap<String, (Option<String>, bool)> = HashMap::new();
                for item in &mut state.items {
                    if let Some(referrer) = &item.referrer {
                        let (decoded, failed) = if let Some(cached) = unseal_cache.get(referrer) {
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
                    sanitize_loaded_item_paths(item);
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
                        if !state.post_processing.iter().any(|p| p.id == item.id) {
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
                for pending in &mut state.post_processing {
                    let sanitized = state
                        .items
                        .iter()
                        .find(|item| item.id == pending.id)
                        .map(|item| item.target_path.clone());
                    if let Some(sanitized) = sanitized {
                        pending.target_path = sanitized;
                    }
                }
                let dropped = apply_state_item_cap(&mut state, MAX_STATE_ITEMS);
                if dropped > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {dropped} oldest download row(s) past the {MAX_STATE_ITEMS}-row cap"
                    ));
                }
                // Duplicate ids would make finish/cancel hit the wrong row;
                // corrupt state keeps the first occurrence of each id.
                let mut seen_ids = std::collections::HashSet::new();
                state.items.retain(|item| seen_ids.insert(item.id));
                if unseal_failures > 0 {
                    crate::io::diag::note(&format!(
                        "dropped {unseal_failures} sealed referrer(s) that could not be unsealed (different Windows user or machine?)"
                    ));
                }
                state
            }
            Err(_) => {
                backup_corrupt_file(path);
                Self::default()
            }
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
        // DPAPI-seal referrers on a clone so the in-memory state (and the caller's copy)
        // always carries plaintext; only the bytes on disk are sealed.
        let mut sealed = self.clone();
        // Save-side defense in depth for the LG-001 intake cap: a state file can
        // never exceed the row/pending caps on disk even if a caller bypassed intake.
        apply_state_item_cap(&mut sealed, MAX_STATE_ITEMS);
        seal_referrers_with_cache(&mut sealed.items, cache, seal);
        let encoded = toml::to_string_pretty(&sealed)?;
        atomic_fs::write_atomic(path, encoded.as_bytes())?;
        Ok(())
    }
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
        .filter_map(|item| item.referrer.clone())
        .collect();
    let mut failures = 0u32;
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
            "DPAPI sealing failed for {failures} referrer(s); dropped instead of stored unsealed"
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

/// Reads a config/state file as UTF-8 text. `None` means "use defaults": either the file does
/// not exist (first run) or it could not be read. One short retry covers the transient
/// sharing/permission window while an antivirus or indexer holds the file; the former ten
/// attempts could delay every start by five seconds (P3-9). Structural errors are preserved
/// immediately.
fn read_text_or_preserve(path: &Path) -> Option<String> {
    // A directory can never be a config/state file; preserve it without retry storms.
    if path.is_dir() {
        backup_corrupt_file(path);
        return None;
    }
    // Length precheck before reading: fs::read would allocate the whole file
    // even when it is far beyond the cap checked after the read.
    if fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_CONFIG_BYTES as u64 {
        backup_corrupt_file(path);
        return None;
    }
    for attempt in 1..=READ_ATTEMPTS {
        // Bounded read: at most cap+1 bytes are ever allocated, even if the
        // file grows between the metadata precheck above and this read.
        let read_result = fs::File::open(path).and_then(|mut f| {
            let mut buf = Vec::new();
            f.by_ref()
                .take(MAX_CONFIG_BYTES as u64 + 1)
                .read_to_end(&mut buf)?;
            Ok(buf)
        });
        match read_result {
            Ok(bytes) if bytes.len() > MAX_CONFIG_BYTES => {
                backup_corrupt_file(path);
                return None;
            }
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => return Some(text),
                Err(_) => {
                    // Not valid UTF-8 can never parse as TOML: treat as corrupt, keep the bytes.
                    backup_corrupt_file(path);
                    return None;
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                if attempt < READ_ATTEMPTS && is_retryable_read_error(&err) {
                    // Possibly transient (antivirus / indexer holding the file).
                    crate::io::diag::note(&format!(
                        "{} is temporarily unreadable ({err}); retrying once",
                        path.display()
                    ));
                    std::thread::sleep(READ_RETRY_DELAY);
                    continue;
                }
                eprintln!(
                    "[leanget] cannot read {}: {}; preserving it",
                    path.display(),
                    redact_log_text(&err.to_string())
                );
                backup_corrupt_file(path);
                return None;
            }
        }
    }
    None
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
/// earlier backup. Failures are logged (the original then stays where it is).
fn backup_corrupt_file(path: &Path) {
    let base = path.with_extension("toml.corrupt");
    let mut candidate = base.clone();
    let mut n = 0u32;
    while candidate.exists() {
        n += 1;
        if n > 999 {
            eprintln!(
                "[leanget] too many backups next to {}; leaving it",
                path.display()
            );
            return;
        }
        let mut name = base.as_os_str().to_owned();
        name.push(format!(".{n}"));
        candidate = PathBuf::from(name);
    }
    if let Err(err) = fs::rename(path, &candidate) {
        eprintln!(
            "[leanget] cannot move {} to {}: {}; trying to copy it instead",
            path.display(),
            candidate.display(),
            redact_log_text(&err.to_string())
        );
        // The original stays in place and the next save will replace it, so keep a copy —
        // stream-bounded like a read (`take(cap+1)`), so a source that grows
        // or is swapped after the metadata precheck cannot fill the disk.
        let copy_result = (|| -> std::io::Result<()> {
            use std::io::{Read, Write};
            if fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_CONFIG_BYTES as u64 {
                return Err(std::io::Error::other("source exceeds the backup size cap"));
            }
            let src = fs::File::open(path)?;
            let mut dst = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)?;
            let copied = std::io::copy(&mut src.take(MAX_CONFIG_BYTES as u64 + 1), &mut dst)?;
            if copied > MAX_CONFIG_BYTES as u64 {
                return Err(std::io::Error::other("source exceeds the backup size cap"));
            }
            dst.flush()
        })();
        if let Err(copy_err) = copy_result {
            eprintln!(
                "[leanget] cannot back up {} to {}: {}",
                path.display(),
                candidate.display(),
                redact_log_text(&copy_err.to_string())
            );
        }
    }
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
    if let Some(appdata) = appdata {
        return PathBuf::from(appdata).join("LeanGet");
    }
    if let Some(profile) = userprofile {
        return PathBuf::from(profile).join(".leanget");
    }
    PathBuf::from(".leanget")
}

pub fn app_data_dir() -> PathBuf {
    // P-08: resolved once (current_exe() + two is_file() probes + env lookups) instead of on
    // every diag note / path helper call along the startup path.
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        resolve_app_data_dir(
            exe_dir.as_deref(),
            std::env::var_os("APPDATA").as_deref(),
            std::env::var_os("USERPROFILE").as_deref(),
        )
    })
    .clone()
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
    let raw = String::from_utf8(crate::io::atomic_fs::read_capped(path, 64 * 1024)?).ok()?;
    let id = toml::from_str::<ExtensionIdOnly>(&raw).ok()?.extension_id?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
}

fn default_download_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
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
mod tests {
    use super::*;
    use crate::core::model::DownloadId;

    #[test]
    fn config_round_trip_and_clamping() {
        let dir = std::env::temp_dir().join(format!("leanget_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");

        let cfg = Config {
            download_dir: dir.clone(),
            global_speed_limit_bps: 5_000_000,
            max_concurrent_downloads: 99,
            segments_per_download: 0,
            theme: ThemeMode::OledDark,
            close_behavior: CloseBehavior::Quit,
            extension_id: "abcdefghijklmnop".to_string(),
            mini_window_pos: Some(MiniWindowPos {
                x: 100,
                y: 200,
                width: None,
                height: None,
            }),
            last_visible_mode: LastVisibleMode::Mini,
            ..Config::default()
        };
        cfg.save_to(&path).expect("save config");

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.max_concurrent_downloads, 6);
        assert_eq!(loaded.segments_per_download, 1);
        assert_eq!(loaded.global_speed_limit_bps, 5_000_000);
        assert_eq!(loaded.theme, ThemeMode::OledDark);
        assert_eq!(
            loaded.mini_window_pos,
            Some(MiniWindowPos {
                x: 100,
                y: 200,
                width: None,
                height: None,
            })
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn main_window_size_round_trips_and_is_clamped() {
        let dir = std::env::temp_dir().join(format!("leanget_winsize_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");

        let cfg = Config {
            download_dir: dir.clone(),
            main_window_size: Some(MainWindowSize {
                width: 1100,
                height: 700,
            }),
            ..Config::default()
        };
        cfg.save_to(&path).expect("save config");
        let loaded = Config::load_from(&path);
        assert_eq!(
            loaded.main_window_size,
            Some(MainWindowSize {
                width: 1100,
                height: 700
            })
        );

        let absurd = Config {
            download_dir: dir.clone(),
            main_window_size: Some(MainWindowSize {
                width: 10,
                height: 99_999,
            }),
            ..Config::default()
        };
        absurd.save_to(&path).expect("save config");
        let loaded = Config::load_from(&path);
        assert_eq!(
            loaded.main_window_size,
            Some(MainWindowSize {
                width: 640,
                height: 4320
            })
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn fresh_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leanget_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn count_backups(dir: &Path, prefix: &str) -> usize {
        fs::read_dir(dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .count()
    }

    #[test]
    fn non_utf8_config_is_backed_up_not_silently_overwritten() {
        let dir = fresh_dir("cfg_nonutf8");
        let path = dir.join("config.toml");
        let original: &[u8] = &[0xff, 0xfe, 0x00, 0x9f, b'x'];
        fs::write(&path, original).expect("write non-utf8");

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.max_concurrent_downloads, 3);
        // The user's bytes must survive somewhere before any later save replaces config.toml.
        loaded.save_to(&path).expect("save defaults");
        let backup = dir.join("config.toml.corrupt");
        assert_eq!(fs::read(&backup).expect("backup exists"), original);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_config_that_is_not_missing_is_preserved() {
        // A directory at the config path makes `read` fail with a non-NotFound error.
        let dir = fresh_dir("cfg_unreadable");
        let path = dir.join("config.toml");
        fs::create_dir_all(&path).expect("dir as config");
        fs::write(path.join("marker.txt"), b"keep me").expect("marker");

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.max_concurrent_downloads, 3);
        loaded.save_to(&path).expect("save defaults after recovery");
        assert!(
            dir.join("config.toml.corrupt").join("marker.txt").exists(),
            "the unreadable original must be preserved, not overwritten"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_error_classification_retries_only_transient_errors() {
        use std::io::{Error, ErrorKind};
        assert!(is_retryable_read_error(&Error::from(
            ErrorKind::PermissionDenied
        )));
        assert!(is_retryable_read_error(&Error::from_raw_os_error(32)));
        assert!(is_retryable_read_error(&Error::from_raw_os_error(33)));
        assert!(!is_retryable_read_error(&Error::from(ErrorKind::NotFound)));
        assert!(!is_retryable_read_error(&Error::from(
            ErrorKind::InvalidData
        )));
    }

    // P3-9: a locked config must not stall startup for five seconds before the UI exists.
    #[test]
    fn startup_read_retry_budget_stays_under_one_second() {
        assert_eq!(READ_ATTEMPTS, 2);
        assert!(
            READ_RETRY_DELAY * (READ_ATTEMPTS - 1) <= std::time::Duration::from_secs(1),
            "the startup read retry must stay short"
        );
    }

    #[test]
    fn missing_config_is_not_backed_up() {
        let dir = fresh_dir("cfg_missing");
        let path = dir.join("config.toml");
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.max_concurrent_downloads, 3);
        assert_eq!(count_backups(&dir, "config.toml"), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_corruption_keeps_every_backup() {
        let dir = fresh_dir("cfg_repeat");
        let path = dir.join("config.toml");
        fs::write(&path, "first = [bad").expect("write 1");
        let _ = Config::load_from(&path);
        fs::write(&path, "second = [bad").expect("write 2");
        let _ = Config::load_from(&path);

        assert_eq!(count_backups(&dir, "config.toml.corrupt"), 2);
        let contents: Vec<String> = fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .map(|e| fs::read_to_string(e.path()).expect("read backup"))
            .collect();
        assert!(contents.iter().any(|c| c == "first = [bad"));
        assert!(contents.iter().any(|c| c == "second = [bad"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_state_is_backed_up_too() {
        let dir = fresh_dir("state_nonutf8");
        let path = dir.join("state.toml");
        fs::write(&path, [0xffu8, 0xfe, 0x00]).expect("write non-utf8");
        let state = PersistedState::load_from(&path);
        assert!(state.items.is_empty());
        assert!(dir.join("state.toml.corrupt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_config_recovers_with_backup() {
        let dir = std::env::temp_dir().join(format!("leanget_corrupt_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("config.toml");
        fs::write(&path, "not = [valid toml").expect("write corrupt");

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.max_concurrent_downloads, 3);
        assert!(dir.join("config.toml.corrupt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn credentialed_proxy_seal_failure_aborts_the_save() {
        // AR-009: a seal failure must abort the save, never store plaintext.
        let err = seal_proxy_for_save(
            "http://user:secret@proxy.example:8080",
            Path::new("config.toml"),
            |_| Err("boom".to_string()),
        )
        .expect_err("seal failure must abort");
        assert!(matches!(err, ConfigError::Fs(_)), "{err:?}");
        let sealed = seal_proxy_for_save(
            "http://user:secret@proxy.example:8080",
            Path::new("config.toml"),
            |plain| Ok(format!("sealed:{plain}")),
        )
        .expect("seal ok");
        assert_eq!(sealed, "sealed:http://user:secret@proxy.example:8080");
    }

    #[test]
    fn referrer_seal_failure_drops_the_referrer() {
        // AR-009: a seal failure drops the referrer for this save; the row and
        // its other fields survive, and no plaintext token is persisted.
        let mut items = vec![DownloadItem {
            id: DownloadId(1),
            url: "https://example.com/file.zip".into(),
            filename: "file.zip".into(),
            target_path: PathBuf::from("file.zip"),
            part_path: PathBuf::from("file.zip.leanget.part"),
            meta_path: PathBuf::from("file.zip.leanget.meta"),
            status: DownloadStatus::Paused,
            total_bytes: None,
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            referrer: Some("https://example.com/page?token=SECRET".into()),
            user_agent: None,
            cookies: None,
            had_cookies: false,
            url_auth_header: None,
            had_url_auth: false,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: 1,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
        }];
        seal_referrers_with(&mut items, |_| Err("boom".to_string()));
        assert_eq!(items[0].referrer, None);
        assert_eq!(items[0].url, "https://example.com/file.zip");
    }

    #[test]
    fn state_load_normalizes_in_flight_to_paused() {
        let dir = std::env::temp_dir().join(format!("leanget_state_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("state.toml");

        let state = PersistedState {
            items: vec![DownloadItem {
                id: DownloadId(1),
                url: "https://example.com/file.zip".into(),
                filename: "file.zip".into(),
                target_path: dir.join("file.zip"),
                part_path: dir.join("file.zip.leanget.part"),
                meta_path: dir.join("file.zip.leanget.meta"),
                status: DownloadStatus::Downloading,
                total_bytes: Some(1000),
                downloaded_bytes: 500,
                speed_bps: 12345,
                eta_secs: Some(10),
                supports_ranges: true,
                etag: None,
                last_modified: None,
                referrer: None,
                user_agent: None,
                cookies: None,
                had_cookies: false,
                url_auth_header: None,
                had_url_auth: false,
                post_phase: None,
                post_started_unix: None,
                created_at_unix: 1,
                segment_progress: Vec::new(),
                expected_sha256: None,
                sha256_verified: None,
                sha256_error: None,
                extract_error: None,
                post_extract_done: false,
            }],
            stats: PersistedStats::default(),
            ..Default::default()
        };
        state.save_to(&path).expect("save state");

        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].status, DownloadStatus::Paused);
        assert_eq!(loaded.items[0].speed_bps, 0);
        assert_eq!(loaded.items[0].eta_secs, None);

        // A quit or crash during post-processing: the file is already in place, so the row must
        // come back as finished instead of being downloaded again. On disk it reads as
        // `Completed`, which older builds understand, plus the pending entry.
        let mut finalizing = state.clone();
        finalizing.items[0].status = DownloadStatus::Finalizing;
        finalizing.post_processing = vec![PendingPostProcessing {
            id: DownloadId(1),
            resumes: 1,
            target_path: finalizing.items[0].target_path.clone(),
        }];
        finalizing.save_to(&path).expect("save finalizing state");
        let saved = fs::read_to_string(&path).expect("saved text");
        assert!(!saved.contains("Finalizing"), "{saved}");
        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].status, DownloadStatus::Completed);
        assert_eq!(loaded.items[0].speed_bps, 0);
        assert_eq!(loaded.post_processing, finalizing.post_processing);

        // A file that carries the variant name itself is normalized the same way.
        fs::write(&path, saved.replace("\"Completed\"", "\"Finalizing\"")).expect("rewrite");
        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items[0].status, DownloadStatus::Completed);
        assert_eq!(loaded.items[0].speed_bps, 0);
        assert_eq!(loaded.items[0].eta_secs, Some(0));
        assert_eq!(loaded.post_processing.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_state_resanitizes_traversal_and_reserved_targets_on_load() {
        // LG-010: stored filename/target are never trusted. Legitimate custom
        // folders load unchanged; traversal, device-name and ADS leaves are
        // rebuilt sanitized, and part/meta follow the sanitized target.
        let dir =
            std::env::temp_dir().join(format!("leanget_state_sanitize_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let row = |id: u64, filename: &str, target_path: PathBuf| DownloadItem {
            id: DownloadId(id),
            url: "https://example.com/file.zip".into(),
            filename: filename.into(),
            part_path: PathBuf::from("stored.part"),
            meta_path: PathBuf::from("stored.meta"),
            target_path,
            status: DownloadStatus::Paused,
            total_bytes: Some(1000),
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            referrer: None,
            user_agent: None,
            cookies: None,
            had_cookies: false,
            url_auth_header: None,
            had_url_auth: false,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: 1,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
        };
        let state = PersistedState {
            items: vec![
                row(1, "file.zip", PathBuf::from(r"C:\Custom\Sub\file.zip")),
                row(2, r"..\evil.exe", PathBuf::from(r"C:\Dl\..\evil.exe")),
                row(3, "CON.txt", dir.join("CON.txt")),
                // String-built, like a tampered state.toml row: `dir.join` would
                // treat `a:` as a drive prefix and replace the whole path.
                row(
                    4,
                    "a:stream.exe",
                    PathBuf::from(format!("{}\\a:stream.exe", dir.display())),
                ),
                row(5, "rel.zip", PathBuf::from(r"C:rel.zip")),
            ],
            post_processing: vec![
                PendingPostProcessing {
                    id: DownloadId(2),
                    resumes: 0,
                    target_path: PathBuf::from(r"C:\Dl\..\evil.exe"),
                },
                PendingPostProcessing {
                    id: DownloadId(3),
                    resumes: 1,
                    target_path: PathBuf::from(r"C:\wrong\CON.txt"),
                },
            ],
            ..Default::default()
        };
        state.save_to(&path).expect("save state");
        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items.len(), 5);

        let legit = &loaded.items[0];
        assert_eq!(legit.filename, "file.zip");
        assert_eq!(legit.target_path, PathBuf::from(r"C:\Custom\Sub\file.zip"));
        assert_eq!(
            legit
                .part_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("file.zip.leanget.part".to_string())
        );
        assert_eq!(
            legit
                .meta_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("file.zip.leanget.meta".to_string())
        );

        let traversal = &loaded.items[1];
        assert_eq!(traversal.filename, "evil.exe");
        assert_eq!(
            traversal
                .target_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("evil.exe".to_string())
        );
        assert_eq!(
            traversal.target_path.parent(),
            Some(default_download_dir().as_path())
        );
        assert!(
            !traversal
                .target_path
                .components()
                .any(|c| matches!(c, Component::ParentDir)),
            "no parent-dir component may survive load"
        );
        assert_eq!(
            traversal
                .part_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("evil.exe.leanget.part".to_string())
        );

        let device = &loaded.items[2];
        assert_eq!(device.filename, "_CON.txt");
        assert_eq!(device.target_path, dir.join("_CON.txt"));
        assert_eq!(
            device
                .part_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("_CON.txt.leanget.part".to_string())
        );

        let ads = &loaded.items[3];
        assert_eq!(ads.filename, "a_stream.exe");
        assert_eq!(ads.target_path, dir.join("a_stream.exe"));
        assert_eq!(
            ads.meta_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("a_stream.exe.leanget.meta".to_string())
        );

        // Drive-relative targets have no absolute parent and reset to the
        // default download directory (review P3-2).
        let drive_relative = &loaded.items[4];
        assert_eq!(drive_relative.filename, "rel.zip");
        assert_eq!(
            drive_relative.target_path,
            default_download_dir().join("rel.zip")
        );

        // Pending entries: traversal target dropped, surviving entry synced
        // to its row's sanitized target.
        assert_eq!(
            loaded.post_processing.len(),
            1,
            "traversal pending entry must be dropped"
        );
        assert_eq!(loaded.post_processing[0].id, DownloadId(3));
        assert_eq!(loaded.post_processing[0].target_path, dir.join("_CON.txt"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_state_discards_unc_and_device_target_parents() {
        let dir =
            std::env::temp_dir().join(format!("leanget_state_unc_parent_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let row = |id: u64, filename: &str, target_path: PathBuf| DownloadItem {
            id: DownloadId(id),
            url: "https://example.com/file.zip".into(),
            filename: filename.into(),
            part_path: PathBuf::from("stored.part"),
            meta_path: PathBuf::from("stored.meta"),
            target_path,
            status: DownloadStatus::Paused,
            total_bytes: Some(1000),
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            referrer: None,
            user_agent: None,
            cookies: None,
            had_cookies: false,
            url_auth_header: None,
            had_url_auth: false,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: 1,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
        };
        let state = PersistedState {
            items: vec![
                row(1, "unc.zip", PathBuf::from(r"\\server\share\unc.zip")),
                row(2, "device.zip", PathBuf::from(r"\\?\C:\Windows\device.zip")),
                row(3, "ok.zip", PathBuf::from(r"C:\Downloads\ok.zip")),
            ],
            ..Default::default()
        };
        state.save_to(&path).expect("save state");
        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items.len(), 3);
        assert_eq!(
            loaded.items[0].target_path,
            default_download_dir().join("unc.zip")
        );
        assert_eq!(
            loaded.items[1].target_path,
            default_download_dir().join("device.zip")
        );
        assert_eq!(
            loaded.items[2].target_path,
            PathBuf::from(r"C:\Downloads\ok.zip")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_state_preserves_valid_custom_target_paths() {
        let dir =
            std::env::temp_dir().join(format!("leanget_state_preserve_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let target = PathBuf::from(r"C:\Downloads\Sub\archive (1).zip");
        let state = PersistedState {
            items: vec![DownloadItem {
                id: DownloadId(1),
                url: "https://example.com/archive (1).zip".into(),
                filename: "archive (1).zip".into(),
                target_path: target.clone(),
                part_path: PathBuf::from("stored.part"),
                meta_path: PathBuf::from("stored.meta"),
                status: DownloadStatus::Paused,
                total_bytes: Some(1000),
                downloaded_bytes: 0,
                speed_bps: 0,
                eta_secs: None,
                supports_ranges: false,
                etag: None,
                last_modified: None,
                referrer: None,
                user_agent: None,
                cookies: None,
                had_url_auth: false,
                had_cookies: false,
                url_auth_header: None,
                post_phase: None,
                post_started_unix: None,
                created_at_unix: 1,
                segment_progress: Vec::new(),
                expected_sha256: None,
                sha256_verified: None,
                sha256_error: None,
                extract_error: None,
                post_extract_done: false,
            }],
            ..Default::default()
        };
        state.save_to(&path).expect("save state");
        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].filename, "archive (1).zip");
        assert_eq!(
            loaded.items[0].target_path, target,
            "valid custom path must load unchanged"
        );
        assert_eq!(
            loaded.items[0]
                .part_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("archive (1).zip.leanget.part".to_string())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn state_with_referrer(dir: &Path, referrer: Option<&str>) -> PersistedState {
        PersistedState {
            items: vec![DownloadItem {
                id: DownloadId(1),
                url: "https://example.com/file.zip".into(),
                filename: "file.zip".into(),
                target_path: dir.join("file.zip"),
                part_path: dir.join("file.zip.leanget.part"),
                meta_path: dir.join("file.zip.leanget.meta"),
                status: DownloadStatus::Paused,
                total_bytes: Some(1000),
                downloaded_bytes: 500,
                speed_bps: 0,
                eta_secs: None,
                supports_ranges: true,
                etag: None,
                last_modified: None,
                referrer: referrer.map(str::to_string),
                user_agent: None,
                cookies: None,
                had_cookies: false,
                url_auth_header: None,
                had_url_auth: false,
                post_phase: None,
                post_started_unix: None,
                created_at_unix: 1,
                segment_progress: Vec::new(),
                expected_sha256: None,
                sha256_verified: None,
                sha256_error: None,
                extract_error: None,
                post_extract_done: false,
            }],
            stats: PersistedStats::default(),
            ..Default::default()
        }
    }

    #[test]
    fn referrer_is_dpapi_sealed_on_disk_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("leanget_dpapi_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("state.toml");
        let referrer = "https://example.com/page?token=SECRET123";
        let state = state_with_referrer(&dir, Some(referrer));

        state.save_to(&path).expect("save state");
        let saved = fs::read_to_string(&path).expect("saved text");
        assert!(
            saved.contains("dpapi1:"),
            "referrer must be DPAPI-sealed: {saved}"
        );
        assert!(
            !saved.contains("SECRET123"),
            "plaintext token leaked to disk: {saved}"
        );

        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items[0].referrer.as_deref(), Some(referrer));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plaintext_referrer_from_old_state_loads_and_resaves_sealed() {
        let dir =
            std::env::temp_dir().join(format!("leanget_dpapi_migrate_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let referrer = "https://example.com/page?token=SECRET123";
        // Pre-sealing format: write the TOML directly, bypassing save_to's sealing.
        let legacy = toml::to_string_pretty(&state_with_referrer(&dir, Some(referrer)))
            .expect("serialize legacy");
        fs::write(&path, legacy).expect("write legacy");

        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items[0].referrer.as_deref(), Some(referrer));

        loaded.save_to(&path).expect("save migrated");
        let saved = fs::read_to_string(&path).expect("saved text");
        assert!(
            saved.contains("dpapi1:"),
            "migrated state must be sealed: {saved}"
        );
        assert!(
            !saved.contains("SECRET123"),
            "plaintext token leaked after migration: {saved}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_unseals_identical_referrer_blobs_once() {
        let dir = std::env::temp_dir().join(format!("leanget_dpapi_dedup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let base = state_with_referrer(&dir, Some("dpapi1:same-blob"));
        let mut state = base.clone();
        let mut row2 = state.items[0].clone();
        row2.id = DownloadId(2);
        row2.filename = "file2.zip".to_string();
        row2.target_path = dir.join("file2.zip");
        row2.part_path = dir.join("file2.zip.leanget.part");
        row2.meta_path = dir.join("file2.zip.leanget.meta");
        let mut row3 = row2.clone();
        row3.id = DownloadId(3);
        row3.filename = "file3.zip".to_string();
        row3.target_path = dir.join("file3.zip");
        row3.part_path = dir.join("file3.zip.leanget.part");
        row3.meta_path = dir.join("file3.zip.leanget.meta");
        row2.referrer = Some("dpapi1:same-blob".to_string());
        row3.referrer = Some("dpapi1:other-blob".to_string());
        state.items.push(row2);
        state.items.push(row3);
        fs::write(&path, toml::to_string_pretty(&state).expect("serialize")).expect("write");

        let calls = std::cell::Cell::new(0usize);
        let loaded = PersistedState::load_from_with_unsealer(&path, |blob| {
            calls.set(calls.get() + 1);
            Ok(Some(format!("plain:{blob}")))
        });
        assert_eq!(calls.get(), 2, "one unseal per distinct sealed blob");
        assert_eq!(loaded.items.len(), 3);
        assert!(loaded.items.iter().all(|item| {
            item.referrer
                .as_deref()
                .is_some_and(|r| r.starts_with("plain:"))
        }));
        assert_eq!(
            loaded.items[0].referrer.as_deref(),
            Some("plain:dpapi1:same-blob")
        );
        assert_eq!(
            loaded.items[1].referrer.as_deref(),
            Some("plain:dpapi1:same-blob")
        );
        assert_eq!(
            loaded.items[2].referrer.as_deref(),
            Some("plain:dpapi1:other-blob")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seal_cache_reuses_ciphertext_and_refreshes_changed_referrers() {
        let dir = std::env::temp_dir().join(format!("leanget_seal_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("state.toml");
        let base = state_with_referrer(&dir, Some("https://example.com/page?token=A"));
        let mut row2 = base.items[0].clone();
        row2.id = DownloadId(2);
        row2.filename = "file2.zip".to_string();
        row2.target_path = dir.join("file2.zip");
        row2.part_path = dir.join("file2.zip.leanget.part");
        row2.meta_path = dir.join("file2.zip.leanget.meta");
        row2.referrer = Some("https://example.com/page?token=B".to_string());
        let state = PersistedState {
            items: vec![base.items[0].clone(), row2],
            stats: PersistedStats::default(),
            ..Default::default()
        };

        let calls = std::cell::Cell::new(0usize);
        let mut cache = HashMap::new();
        let seal = |plain: &str| -> Result<String, String> {
            calls.set(calls.get() + 1);
            Ok(format!("dpapi1:sealed({plain})"))
        };
        state
            .save_to_with_sealer(&path, &mut cache, seal)
            .expect("save 1");
        assert_eq!(
            calls.get(),
            2,
            "first save seals each distinct referrer once"
        );
        assert_eq!(cache.len(), 2);
        let first = fs::read_to_string(&path).expect("read 1");

        state
            .save_to_with_sealer(&path, &mut cache, seal)
            .expect("save 2");
        assert_eq!(calls.get(), 2, "second save reuses cached ciphertexts");
        assert_eq!(fs::read_to_string(&path).expect("read 2"), first);

        // A changed referrer is sealed once; entries for removed referrers are pruned.
        let mut changed = state.clone();
        changed.items[0].referrer = Some("https://example.com/page?token=C".to_string());
        changed.items[1].referrer = None;
        changed
            .save_to_with_sealer(&path, &mut cache, seal)
            .expect("save 3");
        assert_eq!(calls.get(), 3, "only the newly added referrer is sealed");
        assert_eq!(cache.len(), 1);
        assert!(cache.contains_key("https://example.com/page?token=C"));
        let saved = fs::read_to_string(&path).expect("read 3");
        assert!(saved.contains("dpapi1:sealed(https://example.com/page?token=C)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_sealed_referrer_loads_as_none_without_losing_the_row() {
        let dir =
            std::env::temp_dir().join(format!("leanget_dpapi_corrupt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let corrupt = toml::to_string_pretty(&state_with_referrer(
            &dir,
            Some("dpapi1:!!!not-valid-base64!!!"),
        ))
        .expect("serialize corrupt");
        fs::write(&path, corrupt).expect("write corrupt");

        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].referrer, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn row_url_stays_plaintext_and_roundtrips_unchanged() {
        // LG-SEC-01b decision (RUNBOOK section 69.0b): row URLs are NOT
        // DPAPI-sealed - the documented portable data directory must travel
        // across machines/users, which user/machine-bound seals would break
        // (rows would be dropped at load elsewhere). Pin the current
        // behavior so sealing the row URL later is a deliberate change:
        // a legacy plaintext state loads, re-saves plaintext, and loads
        // again with the identical URL (never a `dpapi1:` value).
        let dir = std::env::temp_dir().join(format!("leanget_row_url_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let legacy =
            toml::to_string_pretty(&state_with_referrer(&dir, None)).expect("serialize legacy");
        fs::write(&path, legacy).expect("write legacy");

        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.items[0].url, "https://example.com/file.zip");

        loaded.save_to(&path).expect("save state");
        let saved = fs::read_to_string(&path).expect("saved text");
        assert!(
            saved.contains("https://example.com/file.zip"),
            "row URL must stay plaintext (69.0b decision): {saved}"
        );
        assert!(
            !saved.contains("dpapi1:"),
            "row URL must not be sealed: {saved}"
        );

        let reloaded = PersistedState::load_from(&path);
        assert_eq!(reloaded.items[0].url, "https://example.com/file.zip");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_style_fields_round_trip_and_default_when_missing() {
        let dir = fresh_dir("cfg_window_style_rt");
        let path = dir.join("config.toml");
        let cfg = Config {
            download_dir: dir.clone(),
            theme: ThemeMode::Dark,
            main_backdrop: MiniBackdrop::Mica,
            use_windows_accent: true,
            density: Density::Compact,
            ..Config::default()
        };
        cfg.save_to(&path).expect("save config");
        let text = fs::read_to_string(&path).expect("read config");
        assert!(text.contains("theme = \"dark\""), "{text}");
        assert!(text.contains("density = \"compact\""), "{text}");
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.main_backdrop, MiniBackdrop::Mica);
        assert!(loaded.use_windows_accent);
        assert_eq!(loaded.density, Density::Compact);

        // Configs written before these fields existed load with the defaults.
        fs::write(&path, "theme = \"oled_dark\"\n").expect("write legacy config");
        let legacy = Config::load_from(&path);
        assert_eq!(legacy.theme, ThemeMode::OledDark);
        assert_eq!(legacy.main_backdrop, MiniBackdrop::Mica);
        assert!(!legacy.use_windows_accent);
        assert_eq!(legacy.density, Density::Comfortable);
    }

    #[test]
    fn appearance_and_focus_fields_round_trip() {
        let dir = fresh_dir("cfg_appearance_rt");
        let path = dir.join("config.toml");

        let cfg = Config {
            download_dir: dir.clone(),
            accent: AccentColor::Violet,
            contrast: ContrastMode::Strong,
            show_segment_progress: false,
            pre_focus_limit_bps: Some(1_500_000),
            ..Config::default()
        };
        cfg.save_to(&path).expect("save config");

        let text = fs::read_to_string(&path).expect("read config");
        assert!(
            text.contains("accent = \"violet\""),
            "snake_case accent: {text}"
        );
        assert!(
            text.contains("contrast = \"strong\""),
            "snake_case contrast: {text}"
        );

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.accent, AccentColor::Violet);
        assert_eq!(loaded.contrast, ContrastMode::Strong);
        assert!(!loaded.show_segment_progress);
        assert_eq!(loaded.pre_focus_limit_bps, Some(1_500_000));

        let none_cfg = Config {
            download_dir: dir.clone(),
            ..Config::default()
        };
        none_cfg.save_to(&path).expect("save config");
        assert_eq!(Config::load_from(&path).pre_focus_limit_bps, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_config_without_new_fields_loads_defaults() {
        let dir = fresh_dir("cfg_old_toml");
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "global_speed_limit_bps = 2000000\ntheme = \"light\"\nsegments_per_download = 5\n",
        )
        .expect("write old config");

        let loaded = Config::load_from(&path);
        assert_eq!(loaded.global_speed_limit_bps, 2_000_000);
        assert_eq!(loaded.theme, ThemeMode::Light);
        assert_eq!(loaded.accent, AccentColor::Sky);
        assert_eq!(loaded.contrast, ContrastMode::Default);
        assert!(loaded.show_segment_progress);
        assert_eq!(loaded.pre_focus_limit_bps, None);
        assert!(loaded.write_zone_identifier);
        assert_eq!(loaded.mini_backdrop, MiniBackdrop::Mica);
        assert_eq!(count_backups(&dir, "config.toml.corrupt"), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn factory_defaults_match_the_intended_first_run_setup() {
        let d = Config::default();
        assert_eq!(d.global_speed_limit_bps, 0, "unlimited speed by default");
        assert_eq!(d.theme, ThemeMode::Dark, "Graphite is the first-run look");
        assert_eq!(d.accent, AccentColor::Sky);
        assert_eq!(d.contrast, ContrastMode::Default);
        assert!(!d.use_windows_accent);
        assert_eq!(d.main_backdrop, MiniBackdrop::Mica);
        assert_eq!(d.density, Density::Comfortable);
        assert_eq!(d.mini_backdrop, MiniBackdrop::Mica);
        assert!(d.mini_auto_collapse);
        assert_eq!(
            d.close_behavior,
            CloseBehavior::Quit,
            "first close quits; tray residency is opt-in via Settings"
        );
        assert!(!d.start_with_windows);
        assert!(!d.start_minimized_to_tray);
        assert_eq!(d.custom_accent_hex, None);
        assert_eq!(d.custom_bg_hex, None);
    }

    #[test]
    fn portable_mode_prefers_exe_data_directory() {
        let exe_dir = fresh_dir("cfg_portable");
        let appdata = exe_dir.join("appdata");
        fs::create_dir_all(&appdata).expect("mkdir");

        let standard = resolve_app_data_dir(Some(&exe_dir), Some(appdata.as_os_str()), None);
        assert_eq!(standard, appdata.join("LeanGet"));

        fs::write(exe_dir.join("portable.flag"), b"").expect("flag");
        let portable = resolve_app_data_dir(Some(&exe_dir), Some(appdata.as_os_str()), None);
        assert_eq!(portable, exe_dir.join("data"));

        let _ = fs::remove_dir_all(&exe_dir);
    }

    #[test]
    fn schedule_and_site_rules_normalize_and_match_hours() {
        let overnight = ScheduleConfig {
            enabled: true,
            start_hour: 23,
            end_hour: 7,
            queue_only_in_window: true,
        };
        assert!(overnight.is_active_at_hour(23));
        assert!(overnight.is_active_at_hour(3));
        assert!(!overnight.is_active_at_hour(7));
        assert!(!overnight.is_active_at_hour(15));

        let daytime = ScheduleConfig {
            enabled: true,
            start_hour: 9,
            end_hour: 17,
            queue_only_in_window: true,
        };
        assert!(daytime.is_active_at_hour(9));
        assert!(daytime.is_active_at_hour(16));
        assert!(!daytime.is_active_at_hour(17));
        assert!(!daytime.is_active_at_hour(2));

        let mut cfg = Config {
            site_rules: vec![
                SiteRule {
                    domain: "  www.GitHub.COM ".into(),
                    subfolder: Some(" Dev ".into()),
                    max_connections: Some(12),
                    show_mini: true,
                },
                SiteRule {
                    domain: "github.com".into(),
                    subfolder: Some("Dup".into()),
                    max_connections: Some(2),
                    show_mini: false,
                },
                SiteRule {
                    domain: "   ".into(),
                    subfolder: None,
                    max_connections: None,
                    show_mini: false,
                },
            ],
            ..Config::default()
        };
        cfg.normalize();
        assert_eq!(cfg.site_rules.len(), 1);
        assert_eq!(cfg.site_rules[0].domain, "github.com");
        assert_eq!(cfg.site_rules[0].subfolder.as_deref(), Some("Dev"));
        assert_eq!(cfg.site_rules[0].max_connections, Some(8));
    }

    #[test]
    fn site_rule_domains_reject_scheme_port_path_and_empty_labels() {
        assert_eq!(
            normalize_site_domain("  www.Example.COM.  ").as_deref(),
            Ok("example.com")
        );
        for raw in [
            "https://example.com",
            "example.com:8080",
            "example.com/path",
            ".example.com",
            "example..com",
            "example com",
            "localhost",
            "   ",
        ] {
            assert!(
                normalize_site_domain(raw).is_err(),
                "{raw} must be rejected"
            );
        }
    }

    #[test]
    fn proxy_url_is_normalized_on_load_and_invalid_values_are_kept() {
        assert_eq!(
            normalize_proxy_url(" 127.0.0.1:8080 ").expect("normalizable"),
            Some("http://127.0.0.1:8080".to_string())
        );
        assert_eq!(
            normalize_proxy_url("https://proxy.example:443").expect("scheme kept"),
            Some("https://proxy.example:443".to_string())
        );
        assert_eq!(normalize_proxy_url("   ").expect("empty"), None);
        assert!(normalize_proxy_url("http://").is_err());
        assert!(normalize_proxy_url(":::").is_err());
        // The reqwest build has no `socks` feature, so a SOCKS URL must be rejected instead of
        // being accepted and then failing on every transfer.
        assert!(normalize_proxy_url("socks5://127.0.0.1:1080").is_err());
        assert!(normalize_proxy_url("socks5h://proxy.example:1080").is_err());

        let mut cfg = Config {
            proxy_url: Some(" 127.0.0.1:8080 ".to_string()),
            ..Config::default()
        };
        cfg.normalize();
        assert_eq!(cfg.proxy_url.as_deref(), Some("http://127.0.0.1:8080"));

        // An invalid value is preserved verbatim so it stays visible and keeps blocking downloads.
        let mut cfg = Config {
            proxy_url: Some("http://".to_string()),
            ..Config::default()
        };
        cfg.normalize();
        assert_eq!(cfg.proxy_url.as_deref(), Some("http://"));
    }

    #[test]
    fn proxy_credentials_are_sealed_at_rest_and_restored_on_load() {
        let dir = std::env::temp_dir().join(format!("leanget-proxy-seal-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");

        let cfg = Config {
            proxy_url: Some("http://user:SECRET@127.0.0.1:8080".to_string()),
            ..Config::default()
        };
        cfg.save_to(&path).expect("save config");
        let stored = fs::read_to_string(&path).expect("stored config");
        assert!(stored.contains("dpapi1:"), "{stored}");
        assert!(
            !stored.contains("SECRET"),
            "proxy password must not be stored in plaintext"
        );
        assert_eq!(
            Config::load_from(&path).proxy_url.as_deref(),
            Some("http://user:SECRET@127.0.0.1:8080")
        );

        // A proxy without userinfo stays plaintext, so portable config copies keep working.
        let plain = Config {
            proxy_url: Some("http://127.0.0.1:8080".to_string()),
            ..Config::default()
        };
        plain.save_to(&path).expect("save plain config");
        let stored_plain = fs::read_to_string(&path).expect("stored plain config");
        assert!(!stored_plain.contains("dpapi1:"), "{stored_plain}");
        assert_eq!(
            Config::load_from(&path).proxy_url.as_deref(),
            Some("http://127.0.0.1:8080")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn peek_extension_id_reads_only_that_field_and_never_writes() {
        let dir = std::env::temp_dir().join(format!("leanget-peek-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");

        assert_eq!(peek_extension_id(&path), None, "missing file");

        fs::write(
            &path,
            "theme = \"dark\"\nextension_id = \" abcdefghijklmnopabcdefghijklmnop \"\n",
        )
        .expect("write");
        assert_eq!(
            peek_extension_id(&path).as_deref(),
            Some("abcdefghijklmnopabcdefghijklmnop")
        );

        fs::write(&path, "this is [not toml").expect("write corrupt");
        assert_eq!(peek_extension_id(&path), None);
        assert!(path.exists(), "a corrupt config must not be moved away");
        assert!(!dir.join("config.toml.corrupt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_item_cap_truncation_keeps_newest_rows_and_caps_pending_entries() {
        let row = |id: u64| DownloadItem {
            id: DownloadId(id),
            url: format!("https://example.com/file-{id}.zip"),
            filename: format!("file-{id}.zip"),
            target_path: PathBuf::from(format!("C:/Downloads/file-{id}.zip")),
            part_path: PathBuf::from("stored.part"),
            meta_path: PathBuf::from("stored.meta"),
            status: DownloadStatus::Paused,
            total_bytes: None,
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            referrer: None,
            user_agent: None,
            cookies: None,
            had_cookies: false,
            url_auth_header: None,
            had_url_auth: false,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: 1,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
        };
        let mut state = PersistedState {
            items: (1..=4).map(row).collect(),
            post_processing: (1..=4)
                .map(|id| PendingPostProcessing {
                    id: DownloadId(id),
                    resumes: 0,
                    target_path: PathBuf::from(format!("C:/Downloads/file-{id}.zip")),
                })
                .collect(),
            ..Default::default()
        };
        let dropped = apply_state_item_cap(&mut state, 2);
        assert_eq!(dropped, 2);
        assert_eq!(
            state.items.iter().map(|i| i.id.0).collect::<Vec<_>>(),
            vec![1, 2],
            "rows are newest-first, so the oldest tail is dropped"
        );
        assert_eq!(state.post_processing.len(), 2);
        assert_eq!(state.post_processing[0].id, DownloadId(1));
    }
}

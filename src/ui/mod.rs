pub mod assets;
pub mod legal;
pub mod main_view;
pub mod mini_view;
pub mod settings_view;
pub(crate) mod shell;
pub mod text_input;
pub mod theme;
pub(crate) mod zip_preview;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::watch;
use url::Url;

use crate::config::{AfterCompletionAction, Config, LastVisibleMode};
use crate::core::engine::DownloadEngine;
use crate::core::model::{DownloadId, DownloadItem, DownloadStatus, EngineSnapshot, PostPhase};
use crate::io::persist::{ConfigPersister, last_config_error};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    Full,
    Mini,
    Tray,
    Quit,
}

/// Seconds between "queue finished" and an automatic sleep/shutdown.
pub const POWER_COUNTDOWN_SECS: u8 = 15;

/// 14 px monochrome icon from `resources/icons/`, tinted by `color`.
pub(crate) fn icon(path: &'static str, color: gpui::Hsla) -> gpui::AnyElement {
    use gpui::prelude::*;
    gpui::svg()
        .path(path)
        .w(gpui::px(14.0))
        .h(gpui::px(14.0))
        .text_color(color)
        .into_any_element()
}

/// Enables tabular numerals so dynamic numbers (speed, sizes, timers) keep a stable width.
pub fn tnum<E: gpui::Styled>(mut el: E) -> E {
    use std::sync::LazyLock;
    // P-10: one shared feature list instead of three heap allocations per call; tnum() runs on
    // every row and number on each 20 Hz frame.
    static TNUM_FEATURES: LazyLock<gpui::FontFeatures> =
        LazyLock::new(|| gpui::FontFeatures(Arc::new(vec![("tnum".to_string(), 1)])));
    let style = el.text_style().get_or_insert_with(Default::default);
    style.font_features = Some(TNUM_FEATURES.clone());
    el
}

// One-line text with a trailing "…" is written `.line_clamp(1).text_ellipsis()` in the views, not
// `.truncate()`: GPUI 0.2.2 caches the first (unbounded) text measurement when `white-space:
// nowrap` is set, so `truncate()` clips the text without ever drawing the ellipsis.

/// Hover tooltip view: one short line on an opaque surface so it stays legible over a backdrop.
pub(crate) struct TextTooltip {
    text: gpui::SharedString,
    theme: theme::ThemeTokens,
}

impl gpui::Render for TextTooltip {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::prelude::*;
        // GPUI anchors `.tooltip(...)` directly at the cursor tip; offset below the pointer
        // so the cursor never covers the tooltip text.
        gpui::div().pt(gpui::px(20.0)).pl(gpui::px(4.0)).child(
            gpui::div()
                .px_2()
                .py_1()
                .max_w(gpui::px(280.0))
                .rounded(theme::metrics::RADIUS_MD)
                .bg(self.theme.surface_alt)
                .border_1()
                .border_color(self.theme.control_border)
                .text_size(theme::metrics::TEXT_CAPTION)
                .text_color(self.theme.text_primary)
                .child(self.text.clone()),
        )
    }
}

/// Builder for `.tooltip(...)`: `el.tooltip(text_tooltip(theme, "Pause"))`.
pub(crate) fn text_tooltip(
    theme: theme::ThemeTokens,
    text: impl Into<gpui::SharedString>,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    use gpui::AppContext as _;
    let text = text.into();
    move |_, cx| {
        cx.new(|_| TextTooltip {
            text: text.clone(),
            theme,
        })
        .into()
    }
}

/// Shared countdown for an after-completion sleep/shutdown. Living in `SharedAppContext` keeps
/// the action alive while the main window is closed to Tray/Mini, and the single slot guarantees
/// only one executor even when several monitors observe the same completion.
#[derive(Debug, Clone, Copy)]
pub struct PowerCountdown {
    pub action: AfterCompletionAction,
    deadline: Instant,
}

impl PowerCountdown {
    /// Whole seconds left, rounded up, for the cancelable UI banner.
    pub fn remaining_secs(self) -> u8 {
        let millis = self
            .deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        millis.div_ceil(1000).min(u128::from(u8::MAX)) as u8
    }
}

#[derive(Debug, Clone)]
pub struct BrowserIntakeNotice {
    pub filename: String,
    pub at: Instant,
}

/// Which on-disk file a corrupt-backup notice refers to (LG-R15-008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorruptFileKind {
    Config,
    State,
}

impl CorruptFileKind {
    pub fn file_label(self) -> &'static str {
        match self {
            Self::Config => "config.toml",
            Self::State => "state.toml",
        }
    }

    /// Parses the persisted `kind` string of a staged notice.
    pub fn from_persisted(kind: &str) -> Option<Self> {
        match kind {
            "config" => Some(Self::Config),
            "state" => Some(Self::State),
            _ => None,
        }
    }

    pub fn as_persisted(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::State => "state",
        }
    }
}

/// A corrupt config/state file was backed up as `.corrupt` at load and
/// defaults were loaded instead (LG-R15-008). Queued in `SharedAppContext`
/// (same slot pattern as [`BrowserIntakeNotice`]) so the GUI can surface it
/// via a tray balloon and a persistent Settings line; the load-time
/// diag/stderr lines stay as the always-on record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorruptBackupNotice {
    pub kind: CorruptFileKind,
    pub backup_path: PathBuf,
}

impl CorruptBackupNotice {
    /// The exact dismissal key persisted in `Config::dismissed_corrupt_backups`.
    pub fn backup_key(&self) -> String {
        self.backup_path.display().to_string()
    }
}

/// Pure visibility predicate (LG-R15-008): a notice shows only when its exact
/// backup path is not in the user's dismissed list.
pub fn corrupt_notice_is_visible(notice: &CorruptBackupNotice, dismissed: &[String]) -> bool {
    let key = notice.backup_key();
    !dismissed.iter().any(|d| d == &key)
}

pub struct SharedAppContext {
    pub engine: Arc<DownloadEngine>,
    pub config: Arc<Mutex<Config>>,
    /// Cached `Arc<Config>` for render paths (LG-008): cloning the full config every frame
    /// at 20 Hz is avoided; invalidated by every `update_config`.
    pub config_cache: Mutex<Option<Arc<Config>>>,
    pub config_persister: ConfigPersister,
    pub mode_tx: watch::Sender<AppMode>,
    pub intake_notice: Mutex<Option<BrowserIntakeNotice>>,
    /// Corrupt config/state backup notices queued at startup (LG-R15-008),
    /// following the `intake_notice` slot pattern; dismissal removes the
    /// entry and persists its path in the config.
    pub corrupt_notices: Mutex<Vec<CorruptBackupNotice>>,
    pub after_completion: Mutex<AfterCompletionAction>,
    /// Armed by a completion monitor; executed by the tray monitor. Access only through the
    /// methods below so the single-slot invariant holds.
    pub power_countdown: Mutex<Option<PowerCountdown>>,
}

impl SharedAppContext {
    pub fn after_completion_action(&self) -> AfterCompletionAction {
        *lock_recover(&self.after_completion)
    }

    pub fn set_after_completion_action(&self, action: AfterCompletionAction) {
        *lock_recover(&self.after_completion) = action;
    }

    /// Arms the countdown once. Returns `false` when an action is already pending or `action`
    /// is not a power action.
    pub fn arm_power_countdown(&self, action: AfterCompletionAction) -> bool {
        if !matches!(
            action,
            AfterCompletionAction::Sleep | AfterCompletionAction::Shutdown
        ) {
            return false;
        }
        let mut slot = lock_recover(&self.power_countdown);
        if slot.is_some() {
            return false;
        }
        *slot = Some(PowerCountdown {
            action,
            deadline: Instant::now() + Duration::from_secs(u64::from(POWER_COUNTDOWN_SECS)),
        });
        true
    }

    pub fn power_countdown(&self) -> Option<PowerCountdown> {
        *lock_recover(&self.power_countdown)
    }

    pub fn cancel_power_countdown(&self) -> bool {
        lock_recover(&self.power_countdown).take().is_some()
    }

    /// Returns the action once its deadline passed; the first caller wins and clears the slot.
    pub fn take_due_power_action(&self) -> Option<AfterCompletionAction> {
        let mut slot = lock_recover(&self.power_countdown);
        if slot
            .as_ref()
            .is_some_and(|countdown| Instant::now() >= countdown.deadline)
        {
            slot.take().map(|countdown| countdown.action)
        } else {
            None
        }
    }

    pub fn notify_browser_intake(&self, filename: String) {
        if let Ok(mut guard) = self.intake_notice.lock() {
            *guard = Some(BrowserIntakeNotice {
                filename,
                at: Instant::now(),
            });
        }
    }

    /// Queues a corrupt-backup notice (LG-R15-008); duplicate paths are kept
    /// once so a config+pending double-delivery shows a single notice.
    pub fn notify_corrupt_backup(&self, kind: CorruptFileKind, backup_path: PathBuf) {
        let mut guard = lock_recover(&self.corrupt_notices);
        if !guard
            .iter()
            .any(|n| n.kind == kind && n.backup_path == backup_path)
        {
            guard.push(CorruptBackupNotice { kind, backup_path });
        }
    }

    /// Queued corrupt-backup notices not yet dismissed (LG-R15-008).
    pub fn visible_corrupt_notices(&self) -> Vec<CorruptBackupNotice> {
        let cfg = self.config_arc();
        let dismissed = &cfg.dismissed_corrupt_backups;
        lock_recover(&self.corrupt_notices)
            .iter()
            .filter(|n| corrupt_notice_is_visible(n, dismissed))
            .cloned()
            .collect()
    }

    /// Dismisses a notice (LG-R15-008): persists its backup path in the
    /// config (per-path, so a future corruption elsewhere still surfaces)
    /// and drops it from the queue so the Settings line disappears at once.
    pub fn dismiss_corrupt_notice(&self, notice: &CorruptBackupNotice) {
        self.update_config(|cfg| cfg.dismiss_corrupt_backup(&notice.backup_path));
        lock_recover(&self.corrupt_notices).retain(|n| n.backup_path != notice.backup_path);
    }

    pub fn active_browser_intake(&self) -> Option<String> {
        let mut guard = self.intake_notice.lock().ok()?;
        let notice = guard.as_ref()?;
        if notice.at.elapsed() < Duration::from_secs(3) {
            Some(notice.filename.clone())
        } else {
            *guard = None;
            None
        }
    }
    /// Requests an `AppMode` change. Returns `false` exactly when the request
    /// was NOT effectively applied: Quit was already absorbing the request, the
    /// engine is shutting down (non-Quit), or a concurrently sent Quit had to
    /// be restored. Callers that must not silently drop a window close (the
    /// `on_window_should_close` handlers) fall back to removing the window.
    pub fn request_mode(&self, mode: AppMode) -> bool {
        // Quit is absorbing: once requested (or once the engine is tearing
        // down), a stale/concurrent non-Quit send must not overwrite it —
        // the mode loop's Tray wait would otherwise lose the quit.
        if self.current_mode() == AppMode::Quit && mode != AppMode::Quit {
            return false;
        }
        if mode != AppMode::Quit && self.engine.is_shutting_down() {
            return false;
        }
        if matches!(mode, AppMode::Full | AppMode::Mini) {
            let last = match mode {
                AppMode::Mini => LastVisibleMode::Mini,
                _ => LastVisibleMode::Full,
            };
            self.update_config(|cfg| cfg.last_visible_mode = last);
        }
        let previous = self.mode_tx.send_replace(mode);
        // Lost-update guard: a Quit sent concurrently between our entry
        // check and this send_replace must win — restore it. The requested
        // mode was not applied, so report false to the caller.
        if previous == AppMode::Quit && mode != AppMode::Quit {
            self.mode_tx.send_replace(AppMode::Quit);
            return false;
        }
        true
    }

    pub fn current_mode(&self) -> AppMode {
        *self.mode_tx.borrow()
    }

    pub fn subscribe_mode(&self) -> watch::Receiver<AppMode> {
        self.mode_tx.subscribe()
    }

    pub fn config_snapshot(&self) -> Config {
        lock_recover(&self.config).clone()
    }

    /// Shared, cached config for per-frame render reads: O(1) after the first call until
    /// the next `update_config` (LG-008). Writers go through `update_config`, which
    /// invalidates the cache, so readers never see a torn or stale-after-write config.
    pub fn config_arc(&self) -> Arc<Config> {
        if let Some(cached) = lock_recover(&self.config_cache).clone() {
            return cached;
        }
        let fresh = Arc::new(lock_recover(&self.config).clone());
        *lock_recover(&self.config_cache) = Some(Arc::clone(&fresh));
        fresh
    }

    /// Applies `f` to the shared config and marks it dirty. The background persister debounces
    /// and coalesces writes, so the UI thread never waits for an fsync/rename.
    pub fn update_config(&self, f: impl FnOnce(&mut Config)) {
        // During quit teardown a mutation would be lost behind the final
        // flush's back; refuse it outright like the engine setters.
        if self.engine.is_shutting_down() {
            return;
        }
        // Re-check inside the config lock: a teardown claimed between the
        // entry check and the mutation must not leave an applied-but-
        // never-dirtied change behind the final flush's ack.
        let engine = Arc::clone(&self.engine);
        apply_config_update(&self.config, |cfg| {
            if !engine.is_shutting_down() {
                f(cfg);
            }
        });
        *lock_recover(&self.config_cache) = None;
        // After quit began the writer is stopped/stopping: marking dirty
        // would vanish silently (or race the final flush snapshot).
        if !self.engine.is_shutting_down() {
            self.config_persister.mark_dirty();
        }
    }

    /// Writes the latest config snapshot immediately. Call this before exiting.
    pub fn flush_config(&self) -> Result<(), String> {
        self.config_persister.flush()
    }

    /// Bounded quit wait for the config writer (mirrors the engine's
    /// state-writer wait), called while still owning the IPC pipe.
    pub fn wait_for_config_writer(&self, timeout: Duration) -> bool {
        self.config_persister.shutdown_bounded(timeout)
    }

    /// Toggles Focus mode (limit = [`FOCUS_MODE_BPS`]) and returns the limit now in force. The
    /// previous limit is stored in the config so leaving Focus restores it (see [`toggle_focus`]).
    pub fn toggle_focus_mode(&self) -> u64 {
        let mut applied = 0;
        self.update_config(|cfg| {
            let change = toggle_focus(
                cfg.global_speed_limit_bps,
                cfg.pre_focus_limit_bps,
                effective_focus_active(cfg),
            );
            cfg.global_speed_limit_bps = change.limit_bps;
            cfg.pre_focus_limit_bps = change.pre_focus_limit_bps;
            cfg.focus_active = Some(change.focus_active);
            applied = change.limit_bps;
        });
        self.engine.set_speed_limit(applied);
        applied
    }

    /// Whether Focus mode is effectively on (single source of truth, see
    /// [`effective_focus_active`]); never derived from the limit value alone.
    pub fn focus_active(&self) -> bool {
        effective_focus_active(&self.config_arc())
    }

    /// Limit Focus mode restores when left (`pre_focus_limit_bps`, or 0 = Unlimited when none was
    /// stored). Only meaningful while [`Self::focus_active`] is true; returns 0 otherwise.
    pub fn focus_restore_limit_bps(&self) -> u64 {
        let cfg = self.config_arc();
        if effective_focus_active(&cfg) {
            cfg.pre_focus_limit_bps.unwrap_or(0)
        } else {
            0
        }
    }

    /// Applies a speed limit the user picked directly (preset, custom box or settings). Picking
    /// the Focus limit itself sets only the limit and leaves the Focus flag untouched, so a
    /// manual 2 MB/s pick never enters Focus; any other value ends Focus (see
    /// [`pre_focus_after_manual_limit`] and [`focus_active_after_manual_limit`]).
    pub fn set_manual_speed_limit(&self, bps: u64) {
        self.update_config(|cfg| {
            cfg.pre_focus_limit_bps = pre_focus_after_manual_limit(bps, cfg.pre_focus_limit_bps);
            cfg.focus_active = focus_active_after_manual_limit(bps, cfg.focus_active);
            cfg.global_speed_limit_bps = bps;
        });
        self.engine.set_speed_limit(bps);
    }

    /// Message of the most recent failed config save, cleared by the next successful save.
    pub fn last_config_error() -> Option<String> {
        last_config_error()
    }
}

/// Locks `m`, recovering the data when a panicking thread poisoned it (config is plain data, so a
/// poisoned lock must not silently drop updates or fall back to defaults).
fn lock_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn apply_config_update(config: &Mutex<Config>, f: impl FnOnce(&mut Config)) {
    let mut guard = lock_recover(config);
    f(&mut guard);
    guard.normalize();
}

/// Test-only synchronous helper retained for the existing persistence ordering tests.
#[cfg(test)]
static CONFIG_SAVE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
fn persist_config(config: &Mutex<Config>, path: &Path) -> Result<(), String> {
    let _serial = lock_recover(&CONFIG_SAVE_LOCK);
    let latest = lock_recover(config).clone();
    latest.save_to(path).map_err(|e| e.to_string())
}

/// Single-slot time-based cache for values that are cheap to keep but expensive to recompute on
/// every render (registry reads, filesystem probes).
pub struct TtlCache<T> {
    ttl: Duration,
    slot: Option<(Instant, T)>,
}

impl<T: Clone> TtlCache<T> {
    pub const fn new(ttl: Duration) -> Self {
        Self { ttl, slot: None }
    }

    /// Returns the cached value while it is younger than the TTL, otherwise recomputes via `read`.
    pub fn get_or_refresh(&mut self, now: Instant, read: impl FnOnce() -> T) -> T {
        if let Some((at, value)) = &self.slot
            && now.saturating_duration_since(*at) < self.ttl
        {
            return value.clone();
        }
        let value = read();
        self.slot = Some((now, value.clone()));
        value
    }

    /// Drops the cached value so the next read recomputes it (e.g. after the underlying state changed).
    pub fn invalidate(&mut self) {
        self.slot = None;
    }
}

pub fn hwnd_from_window(window: &gpui::Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

const MAX_SHORTCUT_BYTES: u64 = 64 * 1024;

/// Reads up to 64 KiB of a Windows `.url` Internet Shortcut file and extracts an `http`/`https` URL.
pub fn parse_internet_shortcut(path: &Path) -> Option<String> {
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_SHORTCUT_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    parse_internet_shortcut_text(&String::from_utf8_lossy(&buf))
}

pub fn parse_internet_shortcut_text(raw: &str) -> Option<String> {
    for line in raw.trim_start_matches('\u{feff}').lines() {
        if let Some(val) = line.strip_prefix("URL=") {
            let trimmed = val.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Extracts `http`/`https` URLs from dropped external `.url` files.
pub fn extract_urls_from_external_paths(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("url")))
        .filter_map(|p| parse_internet_shortcut(p))
        .collect()
}

/// Current Unix time in seconds (for elapsed labels; the engine's own clock is core-private).
pub(crate) fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Row label for a `Finalizing` download (LG-011): names the running step and how long the
/// post-processing run has been going, instead of one opaque state for minutes at a time.
pub(crate) fn finalizing_label(item: &DownloadItem, now_unix: u64) -> String {
    let suffix = item
        .post_started_unix
        .map(|started| now_unix.saturating_sub(started))
        .filter(|&elapsed| elapsed > 0)
        .map(|elapsed| format!(" · {elapsed}s"))
        .unwrap_or_default();
    match item.post_phase {
        Some(PostPhase::Hashing) => format!("Hashing…{suffix}"),
        Some(PostPhase::Extracting) => format!("Extracting…{suffix}"),
        None => "Finalizing…".to_string(),
    }
}

/// Appends `bytes` formatted like [`format_bytes`] into an existing buffer (P-21), avoiding a
/// fresh string allocation per formatted value.
pub(crate) fn push_format_bytes(out: &mut String, bytes: u64) {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    // Round first, then pick the unit, so e.g. 1048575 B shows "1.0 MB" instead of "1024 KB".
    let mb_tenths = (b / MIB * 10.0).round() as u64;
    let kb = (b / KIB).round() as u64;
    if b >= GIB || mb_tenths >= 10_240 {
        let _ = write!(out, "{:.2} GB", b / GIB);
    } else if b >= MIB || kb >= 1024 {
        let _ = write!(out, "{}.{} MB", mb_tenths / 10, mb_tenths % 10);
    } else if b >= KIB {
        let _ = write!(out, "{kb} KB");
    } else {
        let _ = write!(out, "{bytes} B");
    }
}

/// Display-tier key for [`push_format_bytes`]: two byte counts share a key iff they format to
/// the same string. Tier 0 is raw bytes (`B`), 1 is rounded KiB (`KB`), 2 is tenths of MiB
/// (`MB`), and 3 is hundredths of GiB (`GB`, matching `{:.2}`), with the same round-then-pick-unit
/// carries as the formatter (e.g. 1 MiB - 1 already keys as `"1.0 MB"`). Row status caches key
/// their downloaded/total inputs on this so sub-display byte ticks reuse the cached text.
pub(crate) fn display_bytes_key(bytes: u64) -> (u8, u64) {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    let mb_tenths = (b / MIB * 10.0).round() as u64;
    let kb = (b / KIB).round() as u64;
    if b >= GIB || mb_tenths >= 10_240 {
        // `{:.2}` rounds ties to even, so the GB key must too: `.round()` (ties away
        // from zero) would key 1.125 GiB (112.5 hundredths) as 113 while the formatter
        // renders "1.12 GB" — a stale-cache window. `round_ties_even` is stable since
        // Rust 1.77 and this crate is edition 2024 (requires >= 1.85), so it is safe.
        (3, (b / GIB * 100.0).round_ties_even() as u64)
    } else if b >= MIB || kb >= 1024 {
        (2, mb_tenths)
    } else if b >= KIB {
        (1, kb)
    } else {
        (0, bytes)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    let mut out = String::new();
    push_format_bytes(&mut out, bytes);
    out
}

/// Appends `bps` formatted like [`format_speed`] into an existing buffer (P-21).
pub(crate) fn push_format_speed(out: &mut String, bps: u64) {
    if bps == 0 {
        out.push_str("0 B/s");
        return;
    }
    push_format_bytes(out, bps);
    out.push_str("/s");
}

pub fn format_speed(bps: u64) -> String {
    let mut out = String::new();
    push_format_speed(&mut out, bps);
    out
}

/// Speed limit applied by the "Focus 2M" button and the tray's Focus toggle.
pub const FOCUS_MODE_BPS: u64 = 2 * 1024 * 1024;

/// Effective Focus state: the single source of truth for every Focus read (UI, tray, monitor).
///
/// An explicit `focus_active` flag always wins. Only legacy configs (`None`, written before the
/// flag existed) are derived, exactly as the old persisted toggle wrote them: entering Focus via
/// the toggle stored the then-current limit in `pre_focus_limit_bps`, and because the old toggle
/// took its *leave* branch whenever the limit already equalled [`FOCUS_MODE_BPS`], a genuine
/// Focus session persists `limit == FOCUS_MODE_BPS` with `pre_focus == Some(previous != FOCUS)`.
///
/// Migration choice for the ambiguous legacy case `limit == FOCUS_MODE_BPS` with no usable stored
/// pre-Focus limit (`None`, or hand-edited `Some(FOCUS_MODE_BPS)`): derive **off**. The manual
/// path never created a stored value, so this shape is a hand-picked 2 MB/s limit (or a hand
/// edit), not a toggle-entered Focus session; the old code displayed it as Focus and toggling it
/// off silently dropped to unlimited, discarding the limit the user had actually picked. The one
/// genuine-Focus sub-case it also maps to off — Focus entered, then the stored value lost by hand
/// — has no restore target to preserve anyway. A stale stored value surviving alongside an
/// explicit `Some(false)` is likewise ignored: only a real (effective) Focus session restores it.
pub fn effective_focus_active(cfg: &Config) -> bool {
    match cfg.focus_active {
        Some(active) => active,
        None => {
            cfg.global_speed_limit_bps == FOCUS_MODE_BPS
                && matches!(
                    cfg.pre_focus_limit_bps,
                    Some(pre) if pre != FOCUS_MODE_BPS
                )
        }
    }
}

/// Result of a Focus toggle: the limit to apply, the limit to remember for leaving Focus, and
/// the explicit Focus flag to persist alongside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusChange {
    pub limit_bps: u64,
    pub pre_focus_limit_bps: Option<u64>,
    pub focus_active: bool,
}

/// Toggles Focus based on the *effective* state, not on the limit value. Entering stores the
/// limit that was active (which may itself be a manually picked [`FOCUS_MODE_BPS`]); leaving a
/// real Focus session restores it verbatim (0 = unlimited when nothing is stored). No
/// `!= FOCUS_MODE_BPS` filter is needed any more: the explicit flag, not the value, decides
/// whether the next toggle leaves, so restoring a stored Focus-sized limit cannot trap the user.
pub fn toggle_focus(
    current_limit_bps: u64,
    stored_pre_focus: Option<u64>,
    focus_active: bool,
) -> FocusChange {
    if focus_active {
        FocusChange {
            limit_bps: stored_pre_focus.unwrap_or(0),
            pre_focus_limit_bps: None,
            focus_active: false,
        }
    } else {
        FocusChange {
            limit_bps: FOCUS_MODE_BPS,
            pre_focus_limit_bps: Some(current_limit_bps),
            focus_active: true,
        }
    }
}

/// What to remember after the user picks `new_limit_bps` by hand. Any other limit ends Focus, so
/// the stored value is dropped; re-picking the Focus limit itself (the "2 MB/s" preset) keeps it,
/// so leaving a genuine Focus session afterwards still restores the pre-Focus limit.
pub fn pre_focus_after_manual_limit(
    new_limit_bps: u64,
    stored_pre_focus: Option<u64>,
) -> Option<u64> {
    if new_limit_bps == FOCUS_MODE_BPS {
        stored_pre_focus
    } else {
        None
    }
}

/// Focus flag after the user picks `new_limit_bps` by hand. Picking the Focus limit itself sets
/// only the limit: a manual 2 MB/s pick never enters Focus, and re-picking it during a genuine
/// Focus session leaves that session untouched. Any other manual limit ends Focus explicitly.
pub fn focus_active_after_manual_limit(
    new_limit_bps: u64,
    stored_focus_active: Option<bool>,
) -> Option<bool> {
    if new_limit_bps == FOCUS_MODE_BPS {
        stored_focus_active
    } else {
        Some(false)
    }
}

/// Minimum time between visible changes of a displayed speed (about 2 Hz).
pub const SPEED_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
/// Time constant of the speed moving average; a single 20 Hz sample moves it by only a few percent.
const SPEED_SMOOTHING_TAU: Duration = Duration::from_millis(2000);

/// Calms a raw speed signal for display: exponential moving average, with the shown number
/// refreshed at most every [`SPEED_REFRESH_INTERVAL`]. A raw 0 shows 0 immediately so a finished
/// or paused download never keeps a stale speed. Time is passed in, so it is testable.
#[derive(Debug, Clone, Default)]
pub struct SpeedSmoother {
    ema_bps: f64,
    shown_bps: u64,
    last_sample: Option<Instant>,
    last_refresh: Option<Instant>,
}

impl SpeedSmoother {
    /// The number to display.
    pub fn value(&self) -> u64 {
        self.shown_bps
    }

    /// Feeds one raw sample. Returns `true` when the displayed value was refreshed (also when it
    /// stayed the same), which callers use to pace secondary displays such as the sparkline.
    pub fn update(&mut self, now: Instant, raw_bps: u64) -> bool {
        if raw_bps == 0 {
            self.ema_bps = 0.0;
        } else if self.ema_bps <= 0.0 {
            self.ema_bps = raw_bps as f64;
        } else {
            let dt = self
                .last_sample
                .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64());
            let alpha = 1.0 - (-dt / SPEED_SMOOTHING_TAU.as_secs_f64()).exp();
            self.ema_bps += alpha * (raw_bps as f64 - self.ema_bps);
        }
        self.last_sample = Some(now);

        let due = self
            .last_refresh
            .is_none_or(|t| now.saturating_duration_since(t) >= SPEED_REFRESH_INTERVAL);
        let dropped_to_zero = raw_bps == 0 && self.shown_bps != 0;
        if due || dropped_to_zero {
            self.shown_bps = self.ema_bps.round() as u64;
            self.last_refresh = Some(now);
            true
        } else {
            false
        }
    }
}

/// Smoothed speeds for the header total and every download row.
#[derive(Debug, Default)]
pub struct SpeedDisplay {
    total: SpeedSmoother,
    rows: HashMap<DownloadId, SpeedSmoother>,
    /// `ids_revision` of the last membership prune; progress-only snapshots
    /// (the 20 Hz common case) skip rebuilding the live-id set entirely.
    live_ids_revision: Option<u64>,
}

impl SpeedDisplay {
    /// Feeds an engine snapshot; returns `true` when the total's displayed value was refreshed.
    /// Smoothers of rows that no longer exist are dropped.
    pub fn ingest(&mut self, now: Instant, snap: &EngineSnapshot) -> bool {
        if self.live_ids_revision != Some(snap.ids_revision) {
            let live: HashSet<DownloadId> = snap.items.iter().map(|item| item.id).collect();
            self.rows.retain(|id, _| live.contains(id));
            self.live_ids_revision = Some(snap.ids_revision);
        }
        // P-09: update only the active rows listed by the snapshot plus smoothers already
        // tracked here; a progress-only tick no longer walks the full history for zeroes.
        // Untracked inactive rows stay untracked (creating a smoother for every historical
        // row per tick would be O(n) map work at 20 Hz).
        for &(id, _) in &snap.active_speeds {
            self.rows.entry(id).or_default();
        }
        for (id, smoother) in &mut self.rows {
            let raw = snap
                .active_speeds
                .iter()
                .find(|(active_id, _)| active_id == id)
                .map_or(0, |(_, speed_bps)| *speed_bps);
            smoother.update(now, raw);
        }
        let total_raw = if snap.active_count == 0 {
            0
        } else {
            snap.total_speed_bps
        };
        self.total.update(now, total_raw)
    }

    pub fn total(&self) -> u64 {
        self.total.value()
    }

    pub fn row(&self, id: DownloadId) -> u64 {
        self.rows.get(&id).map_or(0, SpeedSmoother::value)
    }

    #[cfg(test)]
    fn tracked_rows(&self) -> usize {
        self.rows.len()
    }
}

/// Appends `secs` formatted like [`format_eta`] into an existing buffer (P-21).
pub(crate) fn push_format_eta(out: &mut String, secs: Option<u64>) {
    let Some(s) = secs else {
        out.push('—');
        return;
    };
    if s >= 3600 {
        let _ = write!(out, "{}h {}m", s / 3600, (s % 3600) / 60);
    } else if s >= 60 {
        let _ = write!(out, "{}m {:02}s", s / 60, s % 60);
    } else {
        let _ = write!(out, "{s}s");
    }
}

pub fn format_eta(secs: Option<u64>) -> String {
    let mut out = String::new();
    push_format_eta(&mut out, secs);
    out
}

/// Why a `Completed` row is not a clean success, if it is not: a failed or
/// mismatched SHA-256 check, a requested check that never ran (cancelled
/// post-processing leaves `expected_sha256` without a verdict), or an
/// extraction error. One shared wording for the row, the mini bar and the
/// completion balloon, so no surface calls such a row a plain success.
pub fn completed_issue(item: &DownloadItem) -> Option<String> {
    if !matches!(item.status, DownloadStatus::Completed) {
        return None;
    }
    let mut issues: Vec<String> = Vec::new();
    match (item.sha256_verified, item.sha256_error.as_deref()) {
        (Some(false), _) => issues.push("SHA-256 mismatch".to_string()),
        (_, Some(error)) => issues.push(format!("SHA-256 check failed: {error}")),
        (None, None) if item.expected_sha256.is_some() => {
            issues.push("SHA-256 check skipped (cancelled)".to_string())
        }
        _ => {}
    }
    if let Some(error) = &item.extract_error {
        issues.push(format!("Extract: {error}"));
    }
    if let Some(error) = &item.recycle_error {
        issues.push(format!("Recycle: {error}"));
    }
    (!issues.is_empty()).then(|| issues.join(" · "))
}

/// Exact batch-intake counts: every non-zero outcome is named, so a mixed
/// created / already-queued / failed batch never hides one of its parts.
/// `None` when nothing happened at all.
pub fn batch_counts_label(created: usize, already_queued: usize, failed: usize) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if created > 0 {
        parts.push(format!("{created} queued"));
    }
    if already_queued > 0 {
        parts.push(format!("{already_queued} already queued"));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub fn format_tray_tooltip(snap: &EngineSnapshot) -> String {
    // Failed/queued rows stay visible in every state, not only when idle:
    // a tooltip that only says "2 active" hides the row that needs action.
    let mut counts = String::new();
    if snap.has_queued {
        let queued = snap
            .items
            .iter()
            .filter(|i| matches!(i.status, DownloadStatus::Queued))
            .count();
        let _ = write!(counts, " · {queued} queued");
    }
    if snap.has_error {
        let failed = snap
            .items
            .iter()
            .filter(|i| matches!(i.status, DownloadStatus::Failed { .. }))
            .count();
        let _ = write!(counts, " · {failed} failed");
    }
    if snap.active_count > 0 {
        let pct = snap
            .aggregate_progress
            .map(|p| format!(" · {}%", (p * 100.0).round() as u32))
            .unwrap_or_default();
        format!(
            "LeanGet · {} active · {}{}{}",
            snap.active_count,
            format_speed(snap.total_speed_bps),
            pct,
            counts
        )
    } else if snap.all_paused {
        format!("LeanGet · Paused{counts}")
    } else if counts.is_empty() {
        "LeanGet · Idle".to_string()
    } else {
        format!("LeanGet{counts}")
    }
}

pub fn extract_http_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for token in text.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | ',' | ';'));
        if let Ok(parsed) = Url::parse(trimmed)
            && matches!(parsed.scheme(), "http" | "https")
        {
            let s = parsed.to_string();
            if !urls.contains(&s) {
                urls.push(s);
            }
        }
    }
    urls
}

/// Detects a single direct downloadable file URL (e.g., `.zip`, `.iso`, `.exe`, `.7z`) for the
/// subtle clipboard-sniffer chip without popping up intrusive dialogs.
pub fn detect_direct_download_url(text: &str) -> Option<(String, String)> {
    const EXTENSIONS: [&str; 18] = [
        "zip", "7z", "rar", "tar", "gz", "xz", "zst", "exe", "msi", "msix", "iso", "img", "pdf",
        "mp4", "mkv", "dmg", "deb", "appimage",
    ];
    let trimmed = text.trim();
    // A copied "URL + SHA-256 digest" pair (the download-page shape) is the
    // one multi-token clipboard text that still counts as a direct download:
    // exactly one URL token, and every other token is the digest or its
    // label. Any prose around the link keeps the chip away.
    let url_token = if trimmed.contains(char::is_whitespace) {
        let mut found: Option<&str> = None;
        for token in trimmed.split_whitespace() {
            let token = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | ','));
            if token.starts_with("http://") || token.starts_with("https://") {
                if found.is_some() {
                    return None;
                }
                found = Some(token);
            } else if (token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()))
                || matches!(
                    token.trim_end_matches(':').to_ascii_lowercase().as_str(),
                    "sha256" | "sha-256" | "checksum" | "hash"
                )
            {
                continue;
            } else {
                return None;
            }
        }
        found?
    } else {
        trimmed
    };
    let parsed = Url::parse(url_token).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let last_seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let (_, ext) = last_seg.rsplit_once('.')?;
    if EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
        Some((parsed.to_string(), last_seg.to_string()))
    } else {
        None
    }
}

/// Case-insensitive substring match that avoids allocating a lowercase copy of either side.
/// ASCII letters fold on both sides, so `needle` need not be pre-lowercased (callers save
/// one lowercase `String` per call); non-ASCII bytes match exactly, so this is equivalent
/// to the old `haystack.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())`.
pub(crate) fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let needle = needle.as_bytes();
    haystack.as_bytes().windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle)
            .all(|(h, n)| h.eq_ignore_ascii_case(n))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{DownloadItem, DownloadStatus};

    #[test]
    fn case_insensitive_search_matches_the_old_lowercase_contains() {
        let cases = [
            ("Movie.MKV", "movie"),
            ("Movie.MKV", "MKV"),
            ("archive.tar.gz", "tar"),
            ("no-match", "zip"),
            ("Ärger.zip", "rger"),
            ("ärger.zip", "ÄRGER"),
            ("plain", ""),
            ("ab", "abc"),
        ];
        for (haystack, needle) in cases {
            let needle_lower = needle.to_ascii_lowercase();
            let expected = haystack.to_ascii_lowercase().contains(&needle_lower);
            assert_eq!(
                contains_ascii_case_insensitive(haystack, &needle_lower),
                expected,
                "mismatch for {haystack:?} / {needle:?}"
            );
            assert_eq!(
                contains_ascii_case_insensitive(haystack, needle),
                expected,
                "raw-needle mismatch for {haystack:?} / {needle:?}"
            );
        }
        assert!(contains_ascii_case_insensitive("anything", ""));
    }

    #[test]
    fn corrupt_notice_visible_only_when_backup_path_not_dismissed() {
        // LG-R15-008: dismissal is per exact backup path; a different
        // backup (even of the same kind) still surfaces.
        let notice = CorruptBackupNotice {
            kind: CorruptFileKind::Config,
            backup_path: PathBuf::from("config.toml.corrupt"),
        };
        let other = CorruptBackupNotice {
            kind: CorruptFileKind::State,
            backup_path: PathBuf::from("state.toml.corrupt"),
        };
        assert!(corrupt_notice_is_visible(&notice, &[]));
        assert!(!corrupt_notice_is_visible(
            &notice,
            &["config.toml.corrupt".to_string()]
        ));
        assert!(corrupt_notice_is_visible(
            &notice,
            &["state.toml.corrupt".to_string()]
        ));
        assert!(!corrupt_notice_is_visible(
            &other,
            &["state.toml.corrupt".to_string()]
        ));
        assert_eq!(CorruptFileKind::Config.file_label(), "config.toml");
        assert_eq!(CorruptFileKind::State.file_label(), "state.toml");
        assert_eq!(
            CorruptFileKind::from_persisted(CorruptFileKind::State.as_persisted()),
            Some(CorruptFileKind::State)
        );
        assert_eq!(CorruptFileKind::from_persisted("bogus"), None);
    }

    #[test]
    fn power_countdown_rounds_up_and_reports_expiry() {
        let mut countdown = PowerCountdown {
            action: AfterCompletionAction::Shutdown,
            deadline: Instant::now() + Duration::from_millis(1500),
        };
        assert_eq!(countdown.remaining_secs(), 2);
        countdown.deadline = Instant::now();
        assert_eq!(countdown.remaining_secs(), 0);
    }

    #[test]
    fn formats_bytes_speed_and_eta() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024 * 1024 * 5), "5.0 MB");
        assert_eq!(format_speed(2 * 1024 * 1024), "2.0 MB/s");
        assert_eq!(format_eta(Some(125)), "2m 05s");
        assert_eq!(format_eta(None), "—");
    }

    #[test]
    fn format_bytes_carries_over_after_rounding() {
        // Expected strings derived from exact KiB/MiB/GiB arithmetic, not from the implementation.
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1 KB");
        assert_eq!(format_bytes(1023 * 1024), "1023 KB");
        // 1023.5 KiB rounds to 1024 KB -> must carry into MB.
        assert_eq!(format_bytes(1023 * 1024 + 512), "1.0 MB");
        assert_eq!(format_bytes(1_048_575), "1.0 MB");
        assert_eq!(format_bytes(1_048_576), "1.0 MB");
        // 1023.9 MiB stays in MB.
        assert_eq!(format_bytes(1023 * 1_048_576 + 943_718), "1023.9 MB");
        // 1023.95 MiB rounds to 1024.0 MB -> must carry into GB.
        assert_eq!(format_bytes(1023 * 1_048_576 + 996_148), "1.00 GB");
        assert_eq!(format_bytes(1_073_741_823), "1.00 GB");
        assert_eq!(format_bytes(1_073_741_824), "1.00 GB");
        assert_eq!(format_bytes(u64::MAX), "17179869184.00 GB");
    }

    #[test]
    fn display_bytes_key_agrees_with_push_format_bytes_output() {
        // Boundary values around every tier edge plus the rounding carries, including
        // the GB ties-to-even points (`9 * 2^27` = 1.125 GiB renders "1.12 GB", not
        // "1.13 GB"). Equivalence is asserted over this listed set only — a
        // list-bounded check against the formatter oracle, not a proof for every u64.
        const TIE_9: u64 = 9 * (1 << 27);
        const TIE_25: u64 = 25 * (1 << 27);
        let values = [
            0u64,
            1,
            512,
            1023,
            1024,
            1025,
            1536,
            2047,
            2048,
            1023 * 1024,
            1023 * 1024 + 511,
            1023 * 1024 + 512,
            1_048_575,
            1_048_576,
            1_048_577,
            5 * 1_048_576,
            1023 * 1_048_576 + 943_718,
            1023 * 1_048_576 + 996_148,
            1_073_741_823,
            1_073_741_824,
            1_073_741_825,
            1_073_741_824 + 5 * 1_048_576,
            2 * 1_073_741_824,
            TIE_9 - 1,
            TIE_9,
            TIE_9 + 1,
            TIE_9 + 1_048_576,
            TIE_25 - 1,
            TIE_25,
            TIE_25 + 1,
            TIE_25 + 1_048_576,
            u64::MAX,
        ];
        let rendered = |bytes: u64| {
            let mut out = String::new();
            push_format_bytes(&mut out, bytes);
            out
        };
        for &a in &values {
            for &b in &values {
                assert_eq!(
                    display_bytes_key(a) == display_bytes_key(b),
                    rendered(a) == rendered(b),
                    "key/output parity for {a} vs {b}"
                );
            }
        }
    }

    #[test]
    fn push_formatters_match_the_string_formatters() {
        for bytes in [
            0u64,
            1023,
            1024,
            1_048_575,
            1_048_576,
            1_073_741_824,
            u64::MAX,
        ] {
            let mut out = String::from("prefix:");
            push_format_bytes(&mut out, bytes);
            assert_eq!(
                out,
                format!("prefix:{}", format_bytes(bytes)),
                "bytes {bytes}"
            );
        }
        for bps in [0u64, 512, 1024, 2 * 1_048_576] {
            let mut out = String::new();
            push_format_speed(&mut out, bps);
            assert_eq!(out, format_speed(bps), "speed {bps}");
        }
        for eta in [
            None,
            Some(0u64),
            Some(59),
            Some(60),
            Some(125),
            Some(3600),
            Some(3725),
        ] {
            let mut out = String::new();
            push_format_eta(&mut out, eta);
            assert_eq!(out, format_eta(eta), "eta {eta:?}");
        }
    }

    fn temp_config_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leanget_ui_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir.join("config.toml")
    }

    #[test]
    fn persist_config_writes_latest_state_after_sequential_updates() {
        let path = temp_config_path("persist");
        let config = Mutex::new(Config::default());
        apply_config_update(&config, |c| c.global_speed_limit_bps = 10_351);
        apply_config_update(&config, |c| c.global_speed_limit_bps = 10_462);
        // Saving after both updates must persist the newest value, never an older snapshot.
        persist_config(&config, &path).expect("save");
        assert_eq!(Config::load_from(&path).global_speed_limit_bps, 10_462);
    }

    #[test]
    fn config_updates_survive_a_poisoned_lock() {
        let path = temp_config_path("poison");
        let config = Arc::new(Mutex::new(Config::default()));
        let poisoner = Arc::clone(&config);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock();
            panic!("poison the config lock");
        })
        .join();
        assert!(
            config.lock().is_err(),
            "lock must be poisoned for this test"
        );

        apply_config_update(&config, |c| c.global_speed_limit_bps = 11_017);
        persist_config(&config, &path).expect("save");
        assert_eq!(lock_recover(&config).global_speed_limit_bps, 11_017);
        assert_eq!(Config::load_from(&path).global_speed_limit_bps, 11_017);
    }

    #[test]
    fn persist_config_reports_write_failure() {
        // The parent of the target is a regular file, so the atomic write cannot succeed.
        let blocker = temp_config_path("fail").with_file_name("blocker");
        std::fs::write(&blocker, b"x").expect("write blocker");
        let config = Mutex::new(Config::default());
        assert!(persist_config(&config, &blocker.join("config.toml")).is_err());
    }

    #[test]
    fn ttl_cache_reuses_value_until_expiry_or_invalidation() {
        let mut cache = TtlCache::new(Duration::from_secs(2));
        let t0 = Instant::now();
        let mut reads = 0;
        assert_eq!(
            cache.get_or_refresh(t0, || {
                reads += 1;
                10
            }),
            10
        );
        // Within the TTL the reader must not run again, even if it would return something else.
        assert_eq!(
            cache.get_or_refresh(t0 + Duration::from_millis(1999), || {
                reads += 1;
                20
            }),
            10
        );
        assert_eq!(reads, 1);
        // At/after the TTL the value is recomputed.
        assert_eq!(
            cache.get_or_refresh(t0 + Duration::from_secs(2), || {
                reads += 1;
                30
            }),
            30
        );
        assert_eq!(reads, 2);
        // Explicit invalidation forces a recompute even inside the TTL.
        cache.invalidate();
        assert_eq!(
            cache.get_or_refresh(t0 + Duration::from_secs(2), || {
                reads += 1;
                40
            }),
            40
        );
        assert_eq!(reads, 3);
    }

    #[test]
    fn extracts_valid_http_urls() {
        let input =
            "  https://example.com/a.zip\nftp://ignored.org/b  \"http://localhost:8080/c.exe\" ";
        assert_eq!(
            extract_http_urls(input),
            vec![
                "https://example.com/a.zip".to_string(),
                "http://localhost:8080/c.exe".to_string()
            ]
        );
    }

    #[test]
    fn formats_tray_tooltip_states() {
        let idle = EngineSnapshot::default();
        assert_eq!(format_tray_tooltip(&idle), "LeanGet · Idle");

        let active = EngineSnapshot {
            active_count: 2,
            total_speed_bps: 14 * 1024 * 1024,
            aggregate_progress: Some(0.64),
            ..Default::default()
        };
        assert_eq!(
            format_tray_tooltip(&active),
            "LeanGet · 2 active · 14.0 MB/s · 64%"
        );

        // Failed/queued counts stay visible next to active downloads and
        // replace the misleading bare "Idle" when nothing is running.
        let mut mixed = snapshot_of(
            vec![
                running_item(1, DownloadStatus::Downloading, MIB),
                running_item(2, DownloadStatus::Queued, 0),
                running_item(
                    3,
                    DownloadStatus::Failed {
                        error: "boom".to_string(),
                    },
                    0,
                ),
            ],
            1,
        );
        mixed.has_queued = true;
        mixed.has_error = true;
        assert_eq!(
            format_tray_tooltip(&mixed),
            "LeanGet · 1 active · 1.0 MB/s · 1 queued · 1 failed"
        );
        mixed.active_count = 0;
        assert_eq!(format_tray_tooltip(&mixed), "LeanGet · 1 queued · 1 failed");
    }

    #[test]
    fn completed_issue_names_hash_and_extract_problems() {
        let mut item = running_item(1, DownloadStatus::Completed, 0);
        assert_eq!(completed_issue(&item), None);
        item.expected_sha256 = Some("a".repeat(64));
        assert_eq!(
            completed_issue(&item).as_deref(),
            Some("SHA-256 check skipped (cancelled)")
        );
        item.sha256_verified = Some(false);
        item.extract_error = Some("corrupt".to_string());
        assert_eq!(
            completed_issue(&item).as_deref(),
            Some("SHA-256 mismatch · Extract: corrupt")
        );
        item.sha256_verified = Some(true);
        item.extract_error = None;
        assert_eq!(completed_issue(&item), None);
    }

    #[test]
    fn detects_direct_download_urls_only() {
        assert_eq!(
            detect_direct_download_url("https://example.com/releases/app-1.2.zip"),
            Some((
                "https://example.com/releases/app-1.2.zip".to_string(),
                "app-1.2.zip".to_string()
            ))
        );
        assert_eq!(
            detect_direct_download_url("https://example.com/blog/post"),
            None
        );
        assert_eq!(detect_direct_download_url("not a url"), None);
        // URL + digest pair from a download page is detected; prose is not.
        let digest = "a".repeat(64);
        assert_eq!(
            detect_direct_download_url(&format!("https://example.com/app.zip\nSHA-256: {digest}")),
            Some((
                "https://example.com/app.zip".to_string(),
                "app.zip".to_string()
            ))
        );
        assert_eq!(
            detect_direct_download_url(&format!("get https://example.com/app.zip {digest}")),
            None
        );
        assert_eq!(
            detect_direct_download_url("https://example.com/app.zip https://example.com/other.zip"),
            None
        );
    }

    #[test]
    fn batch_counts_label_names_every_nonzero_outcome() {
        assert_eq!(batch_counts_label(0, 0, 0), None);
        assert_eq!(batch_counts_label(3, 0, 0).as_deref(), Some("3 queued"));
        assert_eq!(
            batch_counts_label(2, 1, 4).as_deref(),
            Some("2 queued · 1 already queued · 4 failed")
        );
        assert_eq!(
            batch_counts_label(0, 2, 1).as_deref(),
            Some("2 already queued · 1 failed")
        );
    }

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn focus_enter_remembers_the_previous_limit() {
        assert_eq!(
            toggle_focus(0, None, false),
            FocusChange {
                limit_bps: FOCUS_MODE_BPS,
                pre_focus_limit_bps: Some(0),
                focus_active: true,
            }
        );
        assert_eq!(
            toggle_focus(5 * MIB, None, false),
            FocusChange {
                limit_bps: FOCUS_MODE_BPS,
                pre_focus_limit_bps: Some(5 * MIB),
                focus_active: true,
            }
        );
        // A stale stored value never survives entering Focus.
        assert_eq!(
            toggle_focus(10 * MIB, Some(MIB), false).pre_focus_limit_bps,
            Some(10 * MIB)
        );
        // Toggling Focus on while a manual 2 MB/s limit is set enters Focus and remembers that
        // very limit; leaving (below) restores it instead of dropping to unlimited.
        assert_eq!(
            toggle_focus(FOCUS_MODE_BPS, None, false),
            FocusChange {
                limit_bps: FOCUS_MODE_BPS,
                pre_focus_limit_bps: Some(FOCUS_MODE_BPS),
                focus_active: true,
            }
        );
    }

    #[test]
    fn focus_leave_restores_stored_limit_or_falls_back_to_unlimited() {
        for before in [0, 300_000, 5 * MIB, 10 * MIB] {
            let on = toggle_focus(before, None, false);
            let off = toggle_focus(on.limit_bps, on.pre_focus_limit_bps, on.focus_active);
            assert_eq!(
                off,
                FocusChange {
                    limit_bps: before,
                    pre_focus_limit_bps: None,
                    focus_active: false,
                }
            );
        }
        // Real Focus with nothing stored (hand-cleared): unlimited.
        assert_eq!(
            toggle_focus(FOCUS_MODE_BPS, None, true),
            FocusChange {
                limit_bps: 0,
                pre_focus_limit_bps: None,
                focus_active: false,
            }
        );
        // Focus entered from a manual 2 MB/s limit restores that limit verbatim; the explicit
        // flag (now false) is what keeps this from trapping the user, not a value filter.
        assert_eq!(
            toggle_focus(FOCUS_MODE_BPS, Some(FOCUS_MODE_BPS), true),
            FocusChange {
                limit_bps: FOCUS_MODE_BPS,
                pre_focus_limit_bps: None,
                focus_active: false,
            }
        );
    }

    #[test]
    fn manual_limit_change_ends_focus_unless_it_is_the_focus_limit() {
        assert_eq!(pre_focus_after_manual_limit(10 * MIB, Some(5 * MIB)), None);
        assert_eq!(pre_focus_after_manual_limit(0, Some(5 * MIB)), None);
        assert_eq!(pre_focus_after_manual_limit(10 * MIB, None), None);
        // Picking the 2 MB/s preset while Focus is on is no change: keep what leaving restores.
        assert_eq!(
            pre_focus_after_manual_limit(FOCUS_MODE_BPS, Some(5 * MIB)),
            Some(5 * MIB)
        );
        assert_eq!(pre_focus_after_manual_limit(FOCUS_MODE_BPS, None), None);
    }

    #[test]
    fn manual_two_mb_pick_never_sets_the_focus_flag() {
        // Manual 2 MB/s from a non-Focus state: flag untouched, so it stays not-Focus.
        assert_eq!(focus_active_after_manual_limit(FOCUS_MODE_BPS, None), None);
        assert_eq!(
            focus_active_after_manual_limit(FOCUS_MODE_BPS, Some(false)),
            Some(false)
        );
        // Re-picking 2 MB/s during a genuine Focus session leaves that session untouched.
        assert_eq!(
            focus_active_after_manual_limit(FOCUS_MODE_BPS, Some(true)),
            Some(true)
        );
        // Any other manual limit ends Focus explicitly, legacy state included.
        assert_eq!(
            focus_active_after_manual_limit(10 * MIB, Some(true)),
            Some(false)
        );
        assert_eq!(focus_active_after_manual_limit(0, None), Some(false));
    }

    #[test]
    fn effective_focus_prefers_the_explicit_flag_and_derives_legacy_state() {
        let cfg = |limit: u64, pre: Option<u64>, flag: Option<bool>| Config {
            global_speed_limit_bps: limit,
            pre_focus_limit_bps: pre,
            focus_active: flag,
            ..Config::default()
        };
        // Explicit flag wins both ways, even over a stale stored pre-Focus limit.
        assert!(!effective_focus_active(&cfg(
            FOCUS_MODE_BPS,
            Some(5 * MIB),
            Some(false)
        )));
        assert!(effective_focus_active(&cfg(
            FOCUS_MODE_BPS,
            Some(5 * MIB),
            Some(true)
        )));
        // Legacy (None): a toggle-entered Focus session derives on.
        assert!(effective_focus_active(&cfg(FOCUS_MODE_BPS, Some(0), None)));
        assert!(effective_focus_active(&cfg(
            FOCUS_MODE_BPS,
            Some(5 * MIB),
            None
        )));
        // Legacy manual 2 MB/s pick (nothing stored) derives off, as does a hand-edited
        // stored Focus-sized limit; neither has a usable restore target.
        assert!(!effective_focus_active(&cfg(FOCUS_MODE_BPS, None, None)));
        assert!(!effective_focus_active(&cfg(
            FOCUS_MODE_BPS,
            Some(FOCUS_MODE_BPS),
            None
        )));
        assert!(!effective_focus_active(&cfg(5 * MIB, Some(5 * MIB), None)));
        assert!(!effective_focus_active(&cfg(0, None, None)));
    }

    fn feed(s: &mut SpeedSmoother, t0: Instant, from_ms: u64, to_ms: u64, bps: u64) {
        let mut ms = from_ms;
        while ms < to_ms {
            s.update(t0 + Duration::from_millis(ms), bps);
            ms += 50;
        }
    }

    #[test]
    fn speed_smoother_converges_to_a_constant_input() {
        let t0 = Instant::now();
        let mut s = SpeedSmoother::default();
        feed(&mut s, t0, 0, 3_000, MIB);
        assert_eq!(s.value(), MIB);
        // Step to a new level: the shown value approaches it within 1% after 15 s.
        feed(&mut s, t0, 3_000, 18_000, 3 * MIB);
        let target = (3 * MIB) as f64;
        assert!(
            (s.value() as f64 - target).abs() / target < 0.01,
            "{}",
            s.value()
        );
    }

    #[test]
    fn speed_smoother_damps_a_single_sample_spike() {
        let t0 = Instant::now();
        let mut s = SpeedSmoother::default();
        feed(&mut s, t0, 0, 10_000, 2 * MIB);
        s.update(t0 + Duration::from_millis(10_000), 20 * MIB);
        let mut peak = 0;
        let mut ms = 10_050;
        while ms < 14_000 {
            s.update(t0 + Duration::from_millis(ms), 2 * MIB);
            peak = peak.max(s.value());
            ms += 50;
        }
        // Raw jumped 10x for one sample; the display may not move more than 30% above baseline.
        assert!(peak < 2 * MIB * 13 / 10, "peak {peak}");
        assert!(
            peak >= 2 * MIB * 99 / 100,
            "display must not dip below the baseline: {peak}"
        );
    }

    #[test]
    fn speed_smoother_shows_zero_immediately() {
        let t0 = Instant::now();
        let mut s = SpeedSmoother::default();
        feed(&mut s, t0, 0, 5_000, 4 * MIB);
        assert!(s.value() > 0);
        // 10 ms after the previous sample (well inside the refresh interval).
        let refreshed = s.update(t0 + Duration::from_millis(5_000 - 50 + 10), 0);
        assert!(refreshed);
        assert_eq!(s.value(), 0);
        // And it comes back quickly with a fresh value instead of ramping up from the old EMA.
        s.update(t0 + Duration::from_millis(6_000), MIB);
        assert_eq!(s.value(), MIB);
    }

    #[test]
    fn speed_smoother_changes_at_most_once_per_refresh_interval() {
        let t0 = Instant::now();
        let mut s = SpeedSmoother::default();
        let mut last_refresh: Option<Instant> = None;
        let mut shown_before = s.value();
        for i in 0..400u64 {
            let now = t0 + Duration::from_millis(i * 50);
            // Noisy but never zero.
            let raw = MIB + (i * 7919 % 13) * 150_000;
            let refreshed = s.update(now, raw);
            if refreshed {
                if let Some(prev) = last_refresh {
                    assert!(
                        now - prev >= SPEED_REFRESH_INTERVAL,
                        "refresh too early at {i}"
                    );
                }
                last_refresh = Some(now);
            } else {
                assert_eq!(
                    s.value(),
                    shown_before,
                    "value moved without a refresh at {i}"
                );
            }
            shown_before = s.value();
        }
        assert!(last_refresh.is_some());
    }

    fn running_item(id: u64, status: DownloadStatus, speed_bps: u64) -> DownloadItem {
        DownloadItem {
            id: DownloadId(id),
            url: "https://example.com/a.bin".to_string(),
            filename: "a.bin".to_string(),
            target_path: PathBuf::from("C:/dl/a.bin"),
            part_path: PathBuf::from("C:/dl/a.bin.leanget.part"),
            meta_path: PathBuf::from("C:/dl/a.bin.leanget.meta"),
            status,
            total_bytes: Some(100 * MIB),
            downloaded_bytes: 0,
            speed_bps,
            eta_secs: None,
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
            created_at_unix: 0,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
            extracted_dir: None,
            extracted_dir_identity: None,
            recycle_pending: false,
            recycle_error: None,
        }
    }

    #[test]
    fn finalizing_label_names_phase_and_elapsed() {
        let mut item = running_item(1, DownloadStatus::Finalizing, 0);
        assert_eq!(finalizing_label(&item, 100), "Finalizing…");
        item.post_phase = Some(PostPhase::Hashing);
        assert_eq!(finalizing_label(&item, 100), "Hashing…");
        item.post_started_unix = Some(97);
        assert_eq!(finalizing_label(&item, 100), "Hashing… · 3s");
        item.post_phase = Some(PostPhase::Extracting);
        assert_eq!(finalizing_label(&item, 100), "Extracting… · 3s");
        assert_eq!(finalizing_label(&item, 90), "Extracting…");
    }

    fn snapshot_of(items: Vec<DownloadItem>, ids_revision: u64) -> EngineSnapshot {
        let active_items: Vec<&DownloadItem> =
            items.iter().filter(|i| i.status.is_active()).collect();
        let active = active_items.len();
        EngineSnapshot {
            total_speed_bps: active_items.iter().map(|i| i.speed_bps).sum(),
            active_count: active,
            active_speeds: active_items.iter().map(|i| (i.id, i.speed_bps)).collect(),
            active_eta_max: active_items.iter().filter_map(|i| i.eta_secs).max(),
            ids_revision,
            items: Arc::new(
                items
                    .into_iter()
                    .map(Arc::new)
                    .collect::<std::collections::VecDeque<_>>(),
            ),
            ..EngineSnapshot::default()
        }
    }

    #[test]
    fn speed_display_prunes_rows_and_zeroes_inactive_ones() {
        let t0 = Instant::now();
        let mut display = SpeedDisplay::default();
        let snap = snapshot_of(
            vec![
                running_item(1, DownloadStatus::Downloading, 2 * MIB),
                running_item(2, DownloadStatus::Downloading, MIB),
                running_item(3, DownloadStatus::Paused, 999),
            ],
            1,
        );
        display.ingest(t0, &snap);
        assert_eq!(display.tracked_rows(), 2);
        assert_eq!(display.row(DownloadId(1)), 2 * MIB);
        assert_eq!(display.row(DownloadId(2)), MIB);
        assert_eq!(
            display.row(DownloadId(3)),
            0,
            "paused rows never show a speed"
        );
        assert_eq!(display.total(), 3 * MIB);

        // Item 2 disappears and item 1 finishes: its smoother is gone / shows 0 at once.
        let later = snapshot_of(vec![running_item(1, DownloadStatus::Completed, 0)], 2);
        display.ingest(t0 + Duration::from_millis(50), &later);
        assert_eq!(display.tracked_rows(), 1);
        assert_eq!(display.row(DownloadId(2)), 0);
        assert_eq!(display.row(DownloadId(1)), 0);
        assert_eq!(display.total(), 0);

        display.ingest(t0 + Duration::from_millis(100), &snapshot_of(Vec::new(), 3));
        assert_eq!(display.tracked_rows(), 0);
    }
}

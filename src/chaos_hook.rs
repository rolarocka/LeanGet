//! Opt-in observability and safety seam for stateful chaos testing (`--features chaos-hook`).
//!
//! Activated strictly when `LEANGET_CHAOS_STATE_FILE` is set in the process environment.
//! When the Cargo feature is disabled (all regular and release builds), this module is not
//! compiled at all (0 bytes overhead).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::core::log_redact::redact_log_text;
use crate::core::model::{DownloadStatus, EngineSnapshot};
use crate::io::atomic_fs::write_atomic;

pub const CHAOS_SCHEMA_VERSION: u32 = 1;
const MAX_EXPORTED_ROWS: usize = 50;
const MAX_EXPORTED_FAILED: usize = 20;

static STATE_FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
static WRITER_STATE: OnceLock<Mutex<WriterState>> = OnceLock::new();
static DIAG_PANIC_COUNT: AtomicU64 = AtomicU64::new(0);
static DIAG_ERROR_COUNT: AtomicU64 = AtomicU64::new(0);
static BLOCKED_TABU_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_BLOCKED_TABU: OnceLock<Mutex<Option<&'static str>>> = OnceLock::new();

#[derive(Default)]
struct WriterState {
    seq: u64,
    last_payload_json: Vec<u8>,
}

/// Returns the configured chaos state output path when `LEANGET_CHAOS_STATE_FILE` is non-empty.
pub fn state_file_path() -> Option<&'static Path> {
    STATE_FILE
        .get_or_init(|| {
            std::env::var_os("LEANGET_CHAOS_STATE_FILE")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        })
        .as_deref()
}

/// Returns true only when compiled with `chaos-hook` AND `LEANGET_CHAOS_STATE_FILE` is set.
pub fn is_active() -> bool {
    state_file_path().is_some()
}

/// Records a blocked tabu action (e.g. registry write, shell open, power action) when active.
/// Returns `true` when the caller must treat the action as a hard no-op.
pub fn block_tabu(action: &'static str) -> bool {
    if !is_active() {
        return false;
    }
    BLOCKED_TABU_COUNT.fetch_add(1, Ordering::Relaxed);
    let slot = LAST_BLOCKED_TABU.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(action);
    true
}

/// Inspects a diagnostic log line written via `diag::note` to surface panics and errors.
pub fn record_diag_line(message: &str) {
    if !is_active() {
        return;
    }
    if message.contains("panic [") {
        DIAG_PANIC_COUNT.fetch_add(1, Ordering::Relaxed);
    } else if message.contains("failed") || message.contains("error") {
        DIAG_ERROR_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// Single source of truth for open overlay/modal flags reported by the UI.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ChaosOverlayState {
    pub show_settings: bool,
    pub context_menu_id: Option<u64>,
    pub zip_preview_open: bool,
    pub zip_preview_loading: bool,
    pub zip_preview_extracting: bool,
    pub zip_preview_entry_count: usize,
    pub zip_preview_selected_count: usize,
    pub show_speed_menu: bool,
    pub duplicate_prompt_open: bool,
    pub power_countdown_active: bool,
    pub clipboard_candidate_open: bool,
    pub armed_delete_id: Option<u64>,
    pub armed_clear_completed: bool,
}

impl ChaosOverlayState {
    pub fn overlay_strict_modal_open(&self) -> bool {
        self.zip_preview_open || self.context_menu_id.is_some()
    }

    pub fn overlay_any_open(&self) -> bool {
        self.overlay_strict_modal_open()
            || self.show_settings
            || self.show_speed_menu
            || self.duplicate_prompt_open
            || self.power_countdown_active
            || self.clipboard_candidate_open
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ChaosStatusCounts {
    pub queued: usize,
    pub probing: usize,
    pub downloading: usize,
    pub paused: usize,
    pub finalizing: usize,
    pub completed: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChaosFailedRow {
    pub id: u64,
    pub url: String,
    pub filename: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChaosRowSummary {
    pub id: u64,
    pub status: &'static str,
    pub url: String,
    pub filename: String,
    pub progress_pct: Option<u8>,
}

/// View-specific fields supplied by `MainView`, `SettingsView`, or `MiniView`.
#[derive(Debug, Clone, Default)]
pub struct ChaosViewInput {
    pub mode: &'static str,
    pub window_active: bool,
    pub window_bounds: [i32; 4],
    pub overlays: ChaosOverlayState,
    pub status_filter: String,
    pub search_text: String,
    pub url_input_len: usize,
    pub focus_inside_modal: Option<bool>,
    pub focused_control_id: Option<String>,
    pub download_scroll_y: Option<f32>,
    pub zip_scroll_y: Option<f32>,
    pub settings_nav: Option<String>,
    pub settings_scroll_y: Option<f32>,
    pub mini_pill_collapsed: Option<bool>,
    pub mini_hovered: Option<bool>,
    pub status_error: Option<String>,
    pub config_error: Option<String>,
}

#[derive(Serialize)]
struct ChaosPayload<'a> {
    schema_version: u32,
    pid: u32,
    mode: &'static str,
    window_active: bool,
    window_bounds: [i32; 4],
    overlay_any_open: bool,
    overlay_strict_modal_open: bool,
    show_settings: bool,
    context_menu_id: Option<u64>,
    zip_preview_open: bool,
    zip_preview_loading: bool,
    zip_preview_extracting: bool,
    zip_preview_entry_count: usize,
    zip_preview_selected_count: usize,
    show_speed_menu: bool,
    duplicate_prompt_open: bool,
    power_countdown_active: bool,
    clipboard_candidate_open: bool,
    armed_delete_id: Option<u64>,
    armed_clear_completed: bool,
    status_filter: &'a str,
    search_text: &'a str,
    url_input_len: usize,
    focus_inside_modal: Option<bool>,
    focused_control_id: Option<&'a str>,
    download_scroll_y: Option<f32>,
    zip_scroll_y: Option<f32>,
    settings_nav: Option<&'a str>,
    settings_scroll_y: Option<f32>,
    mini_pill_collapsed: Option<bool>,
    mini_hovered: Option<bool>,
    ids_revision: u64,
    item_count: usize,
    active_count: usize,
    running_tasks: usize,
    has_queued: bool,
    has_error: bool,
    has_completed: bool,
    total_speed_bps: u64,
    status_counts: ChaosStatusCounts,
    failed_items: Vec<ChaosFailedRow>,
    rows: Vec<ChaosRowSummary>,
    config_error: Option<String>,
    status_error: Option<String>,
    diag_panic_count: u64,
    diag_error_count: u64,
    blocked_tabu_count: u64,
    last_blocked_tabu: Option<&'static str>,
}

#[derive(Serialize)]
struct ChaosEnvelope<'a> {
    seq: u64,
    timestamp_ms: u64,
    #[serde(flatten)]
    payload: ChaosPayload<'a>,
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn status_label(status: &DownloadStatus) -> &'static str {
    match status {
        DownloadStatus::Queued => "Queued",
        DownloadStatus::Probing => "Probing",
        DownloadStatus::Downloading => "Downloading",
        DownloadStatus::Paused => "Paused",
        DownloadStatus::Finalizing => "Finalizing",
        DownloadStatus::Completed => "Completed",
        DownloadStatus::Failed { .. } => "Failed",
    }
}

fn summarize_snapshot(
    snapshot: &EngineSnapshot,
) -> (ChaosStatusCounts, Vec<ChaosFailedRow>, Vec<ChaosRowSummary>) {
    let mut counts = ChaosStatusCounts::default();
    let mut failed_items = Vec::new();
    let mut rows = Vec::new();

    for item in snapshot.items.iter() {
        match &item.status {
            DownloadStatus::Queued => counts.queued += 1,
            DownloadStatus::Probing => counts.probing += 1,
            DownloadStatus::Downloading => counts.downloading += 1,
            DownloadStatus::Paused => counts.paused += 1,
            DownloadStatus::Finalizing => counts.finalizing += 1,
            DownloadStatus::Completed => counts.completed += 1,
            DownloadStatus::Failed { error } => {
                counts.failed += 1;
                if failed_items.len() < MAX_EXPORTED_FAILED {
                    failed_items.push(ChaosFailedRow {
                        id: item.id.0,
                        url: redact_log_text(&item.url),
                        filename: item.filename.clone(),
                        error: redact_log_text(error),
                    });
                }
            }
        }
        if rows.len() < MAX_EXPORTED_ROWS {
            let progress_pct = item.total_bytes.and_then(|total| {
                item.downloaded_bytes
                    .saturating_mul(100)
                    .checked_div(total)
                    .map(|p| p.min(100) as u8)
            });
            rows.push(ChaosRowSummary {
                id: item.id.0,
                status: status_label(&item.status),
                url: redact_log_text(&item.url),
                filename: item.filename.clone(),
                progress_pct,
            });
        }
    }

    (counts, failed_items, rows)
}

/// Atomically publishes the latest view + engine snapshot if the observable payload changed.
pub fn publish(view: &ChaosViewInput, snapshot: &EngineSnapshot) {
    let Some(path) = state_file_path() else {
        return;
    };
    let (status_counts, failed_items, rows) = summarize_snapshot(snapshot);
    let last_blocked_tabu = LAST_BLOCKED_TABU
        .get()
        .and_then(|m| m.lock().ok().and_then(|g| *g));
    let payload = ChaosPayload {
        schema_version: CHAOS_SCHEMA_VERSION,
        pid: std::process::id(),
        mode: view.mode,
        window_active: view.window_active,
        window_bounds: view.window_bounds,
        overlay_any_open: view.overlays.overlay_any_open(),
        overlay_strict_modal_open: view.overlays.overlay_strict_modal_open(),
        show_settings: view.overlays.show_settings,
        context_menu_id: view.overlays.context_menu_id,
        zip_preview_open: view.overlays.zip_preview_open,
        zip_preview_loading: view.overlays.zip_preview_loading,
        zip_preview_extracting: view.overlays.zip_preview_extracting,
        zip_preview_entry_count: view.overlays.zip_preview_entry_count,
        zip_preview_selected_count: view.overlays.zip_preview_selected_count,
        show_speed_menu: view.overlays.show_speed_menu,
        duplicate_prompt_open: view.overlays.duplicate_prompt_open,
        power_countdown_active: view.overlays.power_countdown_active,
        clipboard_candidate_open: view.overlays.clipboard_candidate_open,
        armed_delete_id: view.overlays.armed_delete_id,
        armed_clear_completed: view.overlays.armed_clear_completed,
        status_filter: &view.status_filter,
        search_text: &view.search_text,
        url_input_len: view.url_input_len,
        focus_inside_modal: view.focus_inside_modal,
        focused_control_id: view.focused_control_id.as_deref(),
        download_scroll_y: view.download_scroll_y,
        zip_scroll_y: view.zip_scroll_y,
        settings_nav: view.settings_nav.as_deref(),
        settings_scroll_y: view.settings_scroll_y,
        mini_pill_collapsed: view.mini_pill_collapsed,
        mini_hovered: view.mini_hovered,
        ids_revision: snapshot.ids_revision,
        item_count: snapshot.items.len(),
        active_count: snapshot.active_count,
        running_tasks: snapshot.running_tasks,
        has_queued: snapshot.has_queued,
        has_error: snapshot.has_error,
        has_completed: snapshot.has_completed,
        total_speed_bps: snapshot.total_speed_bps,
        status_counts,
        failed_items,
        rows,
        config_error: view.config_error.as_deref().map(redact_log_text),
        status_error: view.status_error.as_deref().map(redact_log_text),
        diag_panic_count: DIAG_PANIC_COUNT.load(Ordering::Relaxed),
        diag_error_count: DIAG_ERROR_COUNT.load(Ordering::Relaxed),
        blocked_tabu_count: BLOCKED_TABU_COUNT.load(Ordering::Relaxed),
        last_blocked_tabu,
    };

    let Ok(payload_json) = serde_json::to_vec(&payload) else {
        return;
    };

    let state = WRITER_STATE.get_or_init(|| Mutex::new(WriterState::default()));
    let mut guard = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.last_payload_json == payload_json {
        return;
    }
    guard.seq = guard.seq.saturating_add(1);
    let seq = guard.seq;
    guard.last_payload_json = payload_json;
    drop(guard);

    let envelope = ChaosEnvelope {
        seq,
        timestamp_ms: unix_now_ms(),
        payload,
    };
    if let Ok(bytes) = serde_json::to_vec(&envelope) {
        let _ = write_atomic(path, &bytes);
    }
}

/// Helper to read a `UniformListScrollHandle`'s Y offset without risking a `RefCell` panic.
pub fn uniform_scroll_y(handle: &gpui::UniformListScrollHandle) -> Option<f32> {
    handle
        .0
        .try_borrow()
        .ok()
        .map(|s| f32::from(s.base_handle.offset().y))
}

/// Helper to read a `ScrollHandle`'s Y offset.
pub fn scroll_y(handle: &gpui::ScrollHandle) -> f32 {
    f32::from(handle.offset().y)
}

/// Normalizes a GPUI window bounds rect into rounded logical `[x, y, w, h]`.
pub fn window_bounds_rect(window: &gpui::Window) -> [i32; 4] {
    let b = window.bounds();
    [
        f32::from(b.origin.x).round() as i32,
        f32::from(b.origin.y).round() as i32,
        f32::from(b.size.width).round() as i32,
        f32::from(b.size.height).round() as i32,
    ]
}

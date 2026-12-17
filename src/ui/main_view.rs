use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, Focusable, KeyBinding,
    SharedString, Window, actions, div, prelude::*, px, uniform_list,
};

use crate::config::{AfterCompletionAction, CloseBehavior, MainWindowSize};
use crate::core::engine::remote_zip_headers;
use crate::core::filename::sanitize_windows_filename;
use crate::core::hash::{compute_sha256_hex, extract_sha256_from_text};
use crate::core::http::canonical_url;
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot, PostPhase,
};
use crate::io::win32_window::{
    TaskbarProgress, TaskbarProgressState, apply_mini_backdrop, extend_frame_into_client_area,
    flash_taskbar_icon, is_window_minimized, set_immersive_dark_mode,
};
use crate::ui::settings_view::{SettingsBack, SettingsView};
use crate::ui::shell;
use crate::ui::text_input::TextInput;
use crate::ui::theme::{ThemeCache, ThemeTokens, metrics};
use crate::ui::zip_preview::ZipPreviewController;
use crate::ui::{
    AppMode, FOCUS_MODE_BPS, SharedAppContext, SpeedDisplay, detect_direct_download_url,
    extract_http_urls, extract_urls_from_external_paths, finalizing_label, format_bytes,
    format_speed, hwnd_from_window, icon, is_activation_key, push_format_bytes, push_format_eta,
    push_format_speed, text_tooltip, tnum, unix_now_secs,
};

actions!(
    leanget_main,
    [MainPaste, FocusSearch, CloseOverlay, FocusNext, FocusPrev]
);

const SPARKLINE_SAMPLES: usize = 24;
/// Clipboard is polled on a timer instead of on every render (~20 Hz).
const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Slower clipboard poll while another window is active; activating LeanGet polls at once.
const CLIPBOARD_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How often the native Minimize button is looked for while LeanGet is the active window, and
/// while it is not (minimizing then happens through the taskbar or Win+D).
const MINIMIZE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MINIMIZE_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How many dismissed/added clipboard URLs are remembered before the oldest is forgotten.
const DISMISSED_CLIPBOARD_CAP: usize = 64;
/// An armed shift-click delete disarms itself after this long.
const DELETE_ARM_TIMEOUT: Duration = Duration::from_secs(3);
/// Lowest non-zero custom speed limit; smaller values would effectively stall every download.
const MIN_CUSTOM_LIMIT_BPS: u64 = 10 * 1024;
/// Largest custom limit accepted (MB/s); anything above is certainly a typo.
const MAX_CUSTOM_LIMIT_MB_S: f64 = 1_000_000.0;

/// Stable element/focus IDs reused every frame for the segmented filter row.
const FILTER_CHIP_IDS: [&str; 5] = [
    "flt-All",
    "flt-Active",
    "flt-Paused",
    "flt-Done",
    "flt-Failed",
];

/// Cache for the clipboard duplicate-URL check: key `(clipboard fingerprint, ids_revision)`
/// plus the cached "already listed" answer (P-10).
type ClipboardListedCache = Option<((Option<(usize, u64)>, u64), bool)>;
/// Stable element/focus IDs for the speed-menu pills, so the 20 Hz render allocates none.
const SPEED_PILLS: [(&str, &str, u64); 4] = [
    ("pill-0", "Unlimited", 0),
    ("pill-2097152", "2 MB/s", 2 * 1024 * 1024),
    ("pill-5242880", "5 MB/s", 5 * 1024 * 1024),
    ("pill-10485760", "10 MB/s", 10 * 1024 * 1024),
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum HashVerifyState {
    Computing,
    Verified,
    Mismatch,
    Computed(SharedString),
    Error,
}

/// Decides the SHA-256 row state from the computed digest and an optional expected digest.
/// `computed` is `None` when hashing failed. Never touches the clipboard.
fn decide_hash_state(computed: Option<&str>, expected: Option<&str>) -> HashVerifyState {
    match (computed, expected) {
        (None, _) => HashVerifyState::Error,
        (Some(hex), Some(want)) if hex.eq_ignore_ascii_case(want) => HashVerifyState::Verified,
        (Some(_), Some(_)) => HashVerifyState::Mismatch,
        (Some(hex), None) => HashVerifyState::Computed(SharedString::new(hex)),
    }
}

/// Extracts the expected digest from clipboard text, ignoring a digest that LeanGet itself placed
/// on the clipboard (explicit "Copy" action), which would otherwise compare a file against itself
/// or against a previous file.
fn usable_clipboard_hash(
    clipboard_text: Option<&str>,
    last_copied: Option<&str>,
) -> Option<String> {
    let found = extract_sha256_from_text(clipboard_text?)?;
    if last_copied.is_some_and(|own| own.eq_ignore_ascii_case(&found)) {
        None
    } else {
        Some(found)
    }
}

/// A clipboard digest is bound to a single pasted URL only. In a multi-URL paste there is no way
/// to tell which file it belongs to, and attaching it to every URL produced false "hash mismatch"
/// rows for all but one (AIO P3-7).
fn expected_hash_for_urls(
    url_count: usize,
    clipboard_text: Option<&str>,
    last_copied: Option<&str>,
) -> Option<String> {
    if url_count != 1 {
        return None;
    }
    usable_clipboard_hash(clipboard_text, last_copied)
}

/// How much clipboard text the poller scans for a URL/digest. Anything
/// larger is not a pasted download link; the rest is never retained.
const CLIPBOARD_SCAN_CAP: usize = 64 * 1024;

fn clipboard_scan_prefix(text: &str) -> &str {
    if text.len() <= CLIPBOARD_SCAN_CAP {
        return text;
    }
    let mut end = CLIPBOARD_SCAN_CAP;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Change-detection fingerprint without retaining the text: total length
/// plus a hash of the bounded head and tail.
fn clipboard_fingerprint(text: &str) -> (usize, u64) {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    clipboard_scan_prefix(text).hash(&mut hasher);
    if text.len() > CLIPBOARD_SCAN_CAP {
        let mut start = text.len() - CLIPBOARD_SCAN_CAP;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text[start..].hash(&mut hasher);
    }
    (text.len(), hasher.finish())
}

/// Whether the clipboard chip's URL is already listed, compared on the shared canonical form so a
/// fragment or default port does not make the same resource look new (AIO P3-7). The raw string
/// comparison comes first: rows ingested after this change already store the canonical form, so
/// the common case stays allocation-free on the render path; only legacy rows are re-canonicalized.
fn clipboard_url_is_listed<'a>(url: &str, known_urls: impl Iterator<Item = &'a str>) -> bool {
    let Some(candidate) = canonical_url(url) else {
        return false;
    };
    known_urls.into_iter().any(|known| {
        known == candidate || canonical_url(known).as_deref() == Some(candidate.as_str())
    })
}

/// Parses the custom speed box (MB/s, `,` or `.` decimal). `0` means unlimited; tiny positive
/// values are raised to [`MIN_CUSTOM_LIMIT_BPS`].
fn parse_speed_limit_mb(raw: &str) -> Result<u64, String> {
    const HINT: &str = "Enter MB/s as a number >= 0 (0 = unlimited).";
    let mb_s: f64 = raw
        .trim()
        .replace(',', ".")
        .parse()
        .map_err(|_| HINT.to_string())?;
    if !mb_s.is_finite() || mb_s < 0.0 {
        return Err(HINT.to_string());
    }
    if mb_s > MAX_CUSTOM_LIMIT_MB_S {
        return Err(format!(
            "Limit too large (max {MAX_CUSTOM_LIMIT_MB_S:.0} MB/s)."
        ));
    }
    if mb_s == 0.0 {
        return Ok(0);
    }
    Ok(((mb_s * 1024.0 * 1024.0).round() as u64).max(MIN_CUSTOM_LIMIT_BPS))
}

/// Bounded, insertion-ordered set of recently handled strings (oldest evicted first).
struct RecentSet {
    cap: usize,
    order: VecDeque<String>,
}

impl RecentSet {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            order: VecDeque::new(),
        }
    }

    fn contains(&self, value: &str) -> bool {
        self.order.iter().any(|v| v == value)
    }

    fn insert(&mut self, value: String) {
        if self.contains(&value) {
            return;
        }
        if self.order.len() >= self.cap {
            self.order.pop_front();
        }
        self.order.push_back(value);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeleteClick {
    /// First click on a row: show "Confirm delete" and wait.
    Arm { delete_disk: bool },
    /// Remove the row, also deleting the file from disk when `delete_disk` is set.
    Remove { delete_disk: bool },
}

/// Every delete needs an explicit second click. Shift-click on a completed row additionally
/// arms removal of the file from disk; active/queued rows never touch the disk.
fn delete_click_action(is_completed: bool, shift: bool, armed: Option<bool>) -> DeleteClick {
    match armed {
        Some(delete_disk) => DeleteClick::Remove { delete_disk },
        None => DeleteClick::Arm {
            delete_disk: is_completed && shift,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClearClick {
    /// First click only arms ("Confirm clear"); nothing is cleared yet.
    Arm,
    /// Second click executes the clear.
    Clear,
}

/// "Clear completed" needs an explicit second click, like row delete, so a stray click or
/// keyboard activation cannot wipe the completed list in one step (files are untouched).
fn clear_click_action(armed: bool) -> ClearClick {
    if armed {
        ClearClick::Clear
    } else {
        ClearClick::Arm
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToggleAction {
    Pause,
    Resume,
}

/// Queued rows can be paused, but resuming them must go through the queue. `start_now` is a
/// separate user choice ("Start now") because it bypasses `max_concurrent` and the schedule.
fn toggle_action(is_running: bool, is_queued: bool) -> ToggleAction {
    if is_running || is_queued {
        ToggleAction::Pause
    } else {
        ToggleAction::Resume
    }
}

/// Adds every URL via `add`, returning the URLs that failed together with their error text so the
/// caller can keep only those in the input box (resubmitting must not re-add the successes).
#[cfg(test)]
fn add_each(
    urls: Vec<String>,
    mut add: impl FnMut(&str) -> Result<(), String>,
) -> Vec<(String, String)> {
    let mut failed = Vec::new();
    for url in urls {
        if let Err(err) = add(&url) {
            failed.push((url, err));
        }
    }
    failed
}

pub fn bind_main_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-v", MainPaste, Some("LeanGetMain")),
        KeyBinding::new("ctrl-f", FocusSearch, Some("LeanGetMain")),
        KeyBinding::new("escape", CloseOverlay, Some("LeanGetMain")),
        KeyBinding::new("escape", SettingsBack, Some("LeanGetSettings")),
        KeyBinding::new("tab", FocusNext, Some("LeanGetMain")),
        KeyBinding::new("shift-tab", FocusPrev, Some("LeanGetMain")),
        KeyBinding::new("tab", FocusNext, Some("LeanGetSettings")),
        KeyBinding::new("shift-tab", FocusPrev, Some("LeanGetSettings")),
    ]);
}

/// Per-row display inputs that are not part of the engine's `DownloadItem`.
struct RowView<'a> {
    /// Smoothed speed shown instead of the raw 20 Hz value.
    shown_speed_bps: u64,
    /// Draw one bar per segment (otherwise a single overall bar).
    show_segments: bool,
    hash_state: Option<&'a HashVerifyState>,
    delete_armed: bool,
    /// `unix_now_secs()` sampled once per render frame for finalizing elapsed labels (P-21).
    now_unix: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusFilter {
    All,
    Active,
    Paused,
    Completed,
    Failed,
}

impl StatusFilter {
    fn matches(self, status: &DownloadStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(
                status,
                DownloadStatus::Queued
                    | DownloadStatus::Probing
                    | DownloadStatus::Downloading
                    | DownloadStatus::Finalizing
            ),
            Self::Paused => matches!(status, DownloadStatus::Paused),
            Self::Completed => matches!(status, DownloadStatus::Completed),
            Self::Failed => matches!(status, DownloadStatus::Failed { .. }),
        }
    }
}

/// Maps a visible list position to a snapshot row index. With no status
/// filter and no search text the mapping is the identity, so the common
/// case allocates no `Vec` and scans no rows per render; any filter or
/// search keeps the exact filtered-index list the render used before.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowIndexMap {
    Identity(usize),
    Filtered(Vec<usize>),
}

impl RowIndexMap {
    fn build(
        items: &VecDeque<Arc<DownloadItem>>,
        filter: StatusFilter,
        search_query: &str,
    ) -> Self {
        if filter == StatusFilter::All && search_query.is_empty() {
            return Self::Identity(items.len());
        }
        Self::Filtered(
            items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    filter.matches(&item.status)
                        && (search_query.is_empty()
                            || crate::ui::contains_ascii_case_insensitive(
                                &item.filename,
                                search_query,
                            ))
                })
                .map(|(ix, _)| ix)
                .collect(),
        )
    }

    fn len(&self) -> usize {
        match self {
            Self::Identity(len) => *len,
            Self::Filtered(indices) => indices.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn get(&self, ix: usize) -> Option<usize> {
        match self {
            Self::Identity(len) => (ix < *len).then_some(ix),
            Self::Filtered(indices) => indices.get(ix).copied(),
        }
    }
}

/// Whether a fresh engine snapshot should repaint the full window (LG-008). Structural
/// changes (membership, completions, the power countdown) always repaint; while the window
/// is inactive they are the only repaint reason; while active, any visible summary or
/// smoothed-speed change repaints, and a fully unchanged snapshot is skipped.
fn main_snapshot_should_notify(
    prev: &EngineSnapshot,
    next: &EngineSnapshot,
    speed_changed: bool,
    structural: bool,
    window_active: bool,
) -> bool {
    if structural {
        return true;
    }
    if !window_active {
        return false;
    }
    speed_changed
        || prev.total_speed_bps != next.total_speed_bps
        || prev.active_count != next.active_count
        || prev.running_tasks != next.running_tasks
        || prev.aggregate_progress != next.aggregate_progress
        || prev.speed_limit_bps != next.speed_limit_bps
        || prev.all_paused != next.all_paused
        || prev.has_error != next.has_error
        || prev.has_completed != next.has_completed
        || prev.has_queued != next.has_queued
        || prev.schedule_waiting != next.schedule_waiting
}

pub struct MainView {
    shared: Arc<SharedAppContext>,
    focus_handle: FocusHandle,
    url_input: Entity<TextInput>,
    search_input: Entity<TextInput>,
    custom_speed_input: Entity<TextInput>,
    settings_view: Entity<SettingsView>,
    snapshot: EngineSnapshot,
    status_filter: StatusFilter,
    show_settings: bool,
    show_speed_menu: bool,
    speed_menu_was_open: bool,
    status_error: Option<String>,
    taskbar: Option<TaskbarProgress>,
    /// Last `(state, permille)` sent to `ITaskbarList3`: avoids 20 Hz COM calls when the
    /// target is unchanged (P-10).
    last_taskbar_progress: Option<(TaskbarProgressState, Option<u64>)>,
    /// A new row arrived since the last frame; the next render flashes the taskbar icon.
    pending_taskbar_flash: bool,
    /// `EngineSnapshot::ids_revision` of the last `prune_removed_rows` pass.
    pruned_ids_revision: u64,
    /// Tokens used for the previous frame; child inputs are re-themed when they change.
    last_theme: ThemeTokens,
    /// Cached resolved theme (P-10): recomputed only when config, dark mode or accent change.
    theme_cache: ThemeCache,
    /// `ids_revision` of the last membership scan of `seen_ids`/`seen_completed` (LG-008):
    /// progress-only snapshots skip the O(N) scans entirely.
    scanned_ids_revision: Option<u64>,
    /// Completion counter of the last processed snapshot; an increase marks newly
    /// completed rows without scanning (LG-008).
    last_completed_count: u64,
    /// Backdrop material and dark-frame flag last pushed to DWM for this window.
    applied_frame: Option<(crate::config::MiniBackdrop, bool)>,
    /// Download list row spacing, refreshed from config each render.
    density: crate::config::Density,
    seen_ids: HashSet<DownloadId>,
    hash_states: HashMap<DownloadId, HashVerifyState>,
    /// Per-row element IDs, filename tooltip text and lazily created focus handles (P-15).
    row_caches: HashMap<DownloadId, RowIdCache>,
    speed_history: VecDeque<u64>,
    /// Smoothed header/row speeds (the raw engine snapshot jumps at 20 Hz).
    speed_display: SpeedDisplay,
    /// URLs the user dismissed or already added from the clipboard chip (bounded).
    dismissed_clipboard: RecentSet,
    /// Whether this window is the active one; slows the clipboard poll while it is not.
    window_active: bool,
    /// True while one clipboard read runs on the background executor (RB-25).
    clipboard_busy: bool,
    /// Last clipboard sequence number handled by the poller (P-11): an unchanged sequence skips
    /// the executor spawn and `OpenClipboard` entirely.
    last_clipboard_seq: Option<u32>,
    /// Fingerprint (length + head/tail hash) of the last clipboard text:
    /// the full text -- possibly large or sensitive -- is never retained.
    last_clipboard_fingerprint: Option<(usize, u64)>,
    /// SHA-256 digest extracted from the last clipboard text, if any.
    last_clipboard_hash: Option<String>,
    /// Direct-download URL (url, file name) detected in the clipboard.
    clipboard_candidate: Option<(String, String)>,
    /// Cached `clipboard_url_is_listed` result keyed by `(fingerprint, ids_revision)` (P-10).
    clipboard_listed_cache: ClipboardListedCache,
    /// Digest LeanGet last put on the clipboard via the explicit Copy action.
    last_copied_hash: Option<String>,
    speed_input_error: Option<String>,
    /// Row whose delete button is armed ("Confirm delete") and the arming generation.
    armed_delete: Option<(DownloadId, bool)>,
    armed_epoch: u64,
    /// "Clear completed" is armed by its first click and only clears on the second, like
    /// row delete; `clear_epoch` invalidates the disarm timer of an earlier arming.
    armed_clear_completed: bool,
    clear_epoch: u64,
    /// Bumped on every window resize; only the last resize of a drag is persisted.
    size_save_epoch: u64,
    /// Bumped on every URL-bar submit; a slower earlier duplicate probe must not add or prompt.
    url_submit_epoch: u64,
    duplicate_prompt: Option<(DownloadItem, String)>,
    seen_completed: HashSet<DownloadId>,
    power_countdown: Option<(AfterCompletionAction, u8)>,
    /// Stable focus handles for toolbar/footer/global controls (tab navigation). Per-row
    /// handles live in `row_caches`; the prune still filters row-style keys defensively.
    focus_handles: HashMap<SharedString, FocusHandle>,
    /// Invoker handle to refocus when the ZIP preview closes.
    zip_return_focus: Option<FocusHandle>,
    /// Settings invoker handle to refocus when the panel closes.
    settings_return_focus: Option<FocusHandle>,
    /// Handle to focus at the next render (consumed once).
    pending_focus_restore: Option<FocusHandle>,
    /// Anchored right-click context menu for a download row.
    context_menu: Option<RowContextMenu>,
    /// Whether the context menu was open last render (close transitions
    /// restore focus to the row toggle, mirroring the Escape path).
    context_menu_was_open: bool,
    /// Row of the most recently opened context menu, for focus restore.
    last_context_menu_id: Option<DownloadId>,
    /// Remote-ZIP picker overlay (inspect a `.zip` URL and extract selected entries).
    zip_preview: ZipPreviewController,
}

/// Parses the download id out of a per-row focus-handle key (`open-42`, `del-42`, ...).
fn row_control_id(key: &str) -> Option<DownloadId> {
    const ROW_CONTROLS: [&str; 10] = [
        "open", "sha", "cpy", "rev", "next", "now", "reauth", "url", "tog", "del",
    ];
    let (prefix, id) = key.rsplit_once('-')?;
    if !ROW_CONTROLS.contains(&prefix) {
        return None;
    }
    id.parse::<u64>().ok().map(DownloadId)
}

/// True when a URL path ends in `.zip` (query/fragment ignored).
fn looks_like_zip_url(url: &str) -> bool {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let path = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    path.to_ascii_lowercase().ends_with(".zip")
}

/// Whether a failed row should offer "Re-auth" (reopen the page to refresh login/cookies).
///
/// Explicit auth statuses always qualify. A row that carried cookies only qualifies for other
/// errors that a fresh login could plausibly fix, not for transient server-side failures such as
/// `429 Too Many Requests` or `5xx`, where re-authenticating changes nothing.
fn offers_reauth(error: &str, had_cookies: bool) -> bool {
    if error.contains("401")
        || error.contains("403")
        || error.contains("410")
        || crate::ui::contains_ascii_case_insensitive(error, "cookie")
        || crate::ui::contains_ascii_case_insensitive(error, "web page")
    {
        return true;
    }
    if !had_cookies {
        return false;
    }
    let transient_status = [
        "HTTP 408", "HTTP 429", "HTTP 500", "HTTP 502", "HTTP 503", "HTTP 504",
    ]
    .iter()
    .any(|needle| error.contains(needle))
        || crate::ui::contains_ascii_case_insensitive(error, "too many requests")
        || crate::ui::contains_ascii_case_insensitive(error, "timeout")
        || crate::ui::contains_ascii_case_insensitive(error, "timed out");
    !transient_status
}

/// Which per-row buttons `render_download_row` must create. Hidden buttons get no focus handle,
/// so a 20 Hz repaint never formats an ID for a control the row does not show.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RowControls {
    open: bool,
    sha: bool,
    copy: bool,
    reveal: bool,
    next: bool,
    start_now: bool,
    reauth: bool,
    update_url: bool,
    toggle: bool,
    delete: bool,
}

fn row_controls(status: &DownloadStatus, had_cookies: bool, show_copy_hash: bool) -> RowControls {
    let is_completed = status.is_terminal();
    let is_running = status.is_active();
    let is_queued = matches!(status, DownloadStatus::Queued);
    let is_finalizing = matches!(status, DownloadStatus::Finalizing);
    let is_auth_failure = matches!(
        status,
        DownloadStatus::Failed { error } if offers_reauth(error, had_cookies)
    );
    RowControls {
        open: is_completed,
        sha: is_completed,
        copy: is_completed && show_copy_hash,
        reveal: is_completed,
        next: is_queued,
        start_now: is_queued,
        reauth: !is_completed && !is_finalizing && is_auth_failure,
        update_url: !is_completed && !is_finalizing && !is_running && !is_queued,
        // Finalizing keeps its toggle: it explicitly cancels the remaining hash/extract
        // steps via 'cancel_post_processing' (LG-001/LG-005), never via Pause.
        toggle: !is_completed,
        delete: !is_finalizing,
    }
}

/// Per-row element IDs, tooltip filename and lazily created focus handles (P-15), plus the
/// cached status text (P-21). Built the first time a row is rendered so the steady 20 Hz repaint
/// looks the entry up by `DownloadId` without formatting/looking up those IDs or handles; focus
/// handles stay `None` until the matching control is actually shown. Status text is only rebuilt
/// when its inputs change (`RowStatusCache`), so inert rows reuse the cached status `SharedString`
/// without formatting a fresh status text per repaint; dynamic downloading text and the SHA chip
/// label when shown still format per visible row.
struct RowIdCache {
    row_id: SharedString,
    row_filename_id: SharedString,
    row_status_id: SharedString,
    open_id: SharedString,
    sha_id: SharedString,
    copy_id: SharedString,
    reveal_id: SharedString,
    next_id: SharedString,
    now_id: SharedString,
    reauth_id: SharedString,
    url_id: SharedString,
    toggle_id: SharedString,
    delete_id: SharedString,
    filename: SharedString,
    status_text: SharedString,
    status_key: Option<RowStatusCache>,
    open_handle: Option<FocusHandle>,
    sha_handle: Option<FocusHandle>,
    copy_handle: Option<FocusHandle>,
    reveal_handle: Option<FocusHandle>,
    next_handle: Option<FocusHandle>,
    now_handle: Option<FocusHandle>,
    reauth_handle: Option<FocusHandle>,
    url_handle: Option<FocusHandle>,
    toggle_handle: Option<FocusHandle>,
    delete_handle: Option<FocusHandle>,
}

impl RowIdCache {
    fn new(id: DownloadId, filename: &str) -> Self {
        let n = id.0;
        Self {
            row_id: SharedString::from(format!("row-{n}")),
            row_filename_id: SharedString::from(format!("row-filename-{n}")),
            row_status_id: SharedString::from(format!("row-status-{n}")),
            open_id: SharedString::from(format!("open-{n}")),
            sha_id: SharedString::from(format!("sha-{n}")),
            copy_id: SharedString::from(format!("cpy-{n}")),
            reveal_id: SharedString::from(format!("rev-{n}")),
            next_id: SharedString::from(format!("next-{n}")),
            now_id: SharedString::from(format!("now-{n}")),
            reauth_id: SharedString::from(format!("reauth-{n}")),
            url_id: SharedString::from(format!("url-{n}")),
            toggle_id: SharedString::from(format!("tog-{n}")),
            delete_id: SharedString::from(format!("del-{n}")),
            filename: SharedString::new(filename),
            status_text: SharedString::default(),
            status_key: None,
            open_handle: None,
            sha_handle: None,
            copy_handle: None,
            reveal_handle: None,
            next_handle: None,
            now_handle: None,
            reauth_handle: None,
            url_handle: None,
            toggle_handle: None,
            delete_handle: None,
        }
    }
}

/// Inputs that determine one row's status text (P-21). Owned error strings are compared without
/// allocating on a cache hit and cloned only when a key is captured on a cache miss.
enum RowStatusCache {
    Queued {
        schedule_waiting: bool,
        start_hour: u8,
    },
    Probing,
    Downloading {
        shown_speed_bps: u64,
        downloaded: u64,
        total: Option<u64>,
        eta_secs: Option<u64>,
    },
    Paused {
        downloaded: u64,
        total: Option<u64>,
    },
    Finalizing {
        post_phase: Option<PostPhase>,
        post_started_unix: Option<u64>,
        now_unix: u64,
    },
    Completed {
        downloaded: u64,
        total: Option<u64>,
        extract_error: Option<String>,
    },
    Failed {
        error: String,
    },
}

impl RowStatusCache {
    fn capture(
        item: &DownloadItem,
        shown_speed_bps: u64,
        schedule_waiting: bool,
        start_hour: u8,
        now_unix: u64,
    ) -> Self {
        match &item.status {
            DownloadStatus::Queued => Self::Queued {
                schedule_waiting,
                start_hour,
            },
            DownloadStatus::Probing => Self::Probing,
            DownloadStatus::Downloading => Self::Downloading {
                shown_speed_bps,
                downloaded: item.downloaded_bytes,
                total: item.total_bytes,
                eta_secs: item.eta_secs,
            },
            DownloadStatus::Paused => Self::Paused {
                downloaded: item.downloaded_bytes,
                total: item.total_bytes,
            },
            DownloadStatus::Finalizing => Self::Finalizing {
                post_phase: item.post_phase,
                post_started_unix: item.post_started_unix,
                now_unix,
            },
            DownloadStatus::Completed => Self::Completed {
                downloaded: item.downloaded_bytes,
                total: item.total_bytes,
                extract_error: item.extract_error.clone(),
            },
            DownloadStatus::Failed { error } => Self::Failed {
                error: error.clone(),
            },
        }
    }

    fn matches(
        &self,
        item: &DownloadItem,
        shown_speed_bps: u64,
        schedule_waiting: bool,
        start_hour: u8,
        now_unix: u64,
    ) -> bool {
        match (self, &item.status) {
            (
                Self::Queued {
                    schedule_waiting: cached_waiting,
                    start_hour: cached_hour,
                },
                DownloadStatus::Queued,
            ) => *cached_waiting == schedule_waiting && *cached_hour == start_hour,
            (Self::Probing, DownloadStatus::Probing) => true,
            (
                Self::Downloading {
                    shown_speed_bps: cached_speed,
                    downloaded,
                    total,
                    eta_secs,
                },
                DownloadStatus::Downloading,
            ) => {
                *cached_speed == shown_speed_bps
                    && *downloaded == item.downloaded_bytes
                    && *total == item.total_bytes
                    && *eta_secs == item.eta_secs
            }
            (Self::Paused { downloaded, total }, DownloadStatus::Paused) => {
                *downloaded == item.downloaded_bytes && *total == item.total_bytes
            }
            (
                Self::Finalizing {
                    post_phase,
                    post_started_unix,
                    now_unix: cached_now,
                },
                DownloadStatus::Finalizing,
            ) => {
                *post_phase == item.post_phase
                    && *post_started_unix == item.post_started_unix
                    && *cached_now == now_unix
            }
            (
                Self::Completed {
                    downloaded,
                    total,
                    extract_error,
                },
                DownloadStatus::Completed,
            ) => {
                *downloaded == item.downloaded_bytes
                    && *total == item.total_bytes
                    && extract_error.as_deref() == item.extract_error.as_deref()
            }
            (Self::Failed { error }, DownloadStatus::Failed { error: current }) => error == current,
            _ => false,
        }
    }
}

/// Exact status text for one download row (free of GPUI types so it is unit-testable).
/// Writes into one `String` with the single-buffer formatters (P-21), avoiding intermediate
/// `format_bytes`/`format_speed`/`format_eta` allocations.
fn row_status_text(
    item: &DownloadItem,
    shown_speed_bps: u64,
    schedule_waiting: bool,
    start_hour: u8,
    now_unix: u64,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    match &item.status {
        DownloadStatus::Queued => {
            if schedule_waiting {
                let _ = write!(out, "Scheduled · starts {start_hour:02}:00");
            } else {
                out.push_str("Queued");
            }
        }
        DownloadStatus::Probing => out.push_str("Connecting…"),
        DownloadStatus::Downloading => {
            push_format_speed(&mut out, shown_speed_bps);
            out.push_str(" · ");
            push_format_bytes(&mut out, item.downloaded_bytes);
            out.push_str(" of ");
            match item.total_bytes {
                Some(total) => push_format_bytes(&mut out, total),
                None => out.push('?'),
            }
            out.push_str(" · ETA ");
            push_format_eta(&mut out, item.eta_secs);
        }
        DownloadStatus::Paused => {
            out.push_str("Paused · ");
            push_format_bytes(&mut out, item.downloaded_bytes);
            out.push_str(" of ");
            match item.total_bytes {
                Some(total) => push_format_bytes(&mut out, total),
                None => out.push('?'),
            }
        }
        DownloadStatus::Finalizing => {
            out.push_str(&finalizing_label(item, now_unix));
        }
        DownloadStatus::Completed => {
            out.push_str("Completed · ");
            push_format_bytes(&mut out, item.total_bytes.unwrap_or(item.downloaded_bytes));
            if let Some(error) = &item.extract_error {
                out.push_str(" · Extract: ");
                out.push_str(error);
            }
        }
        DownloadStatus::Failed { error } => {
            out.push_str("Failed · ");
            out.push_str(error);
        }
    }
    out
}

/// Returns the cached focus handle for one row control, creating it the first time the control
/// is actually rendered (P-15), mirroring the old lazy `control_handle` behavior.
fn row_focus_handle(slot: &mut Option<FocusHandle>, cx: &mut Context<MainView>) -> FocusHandle {
    if let Some(handle) = slot.as_ref() {
        return handle.clone();
    }
    let handle = cx.focus_handle().tab_stop(true);
    *slot = Some(handle.clone());
    handle
}

#[derive(Clone)]
struct RowContextMenu {
    id: DownloadId,
    position: gpui::Point<gpui::Pixels>,
    /// Per-item focus handles, built at open time (render only borrows the menu).
    handles: HashMap<&'static str, FocusHandle>,
}

impl MainView {
    pub fn new(shared: Arc<SharedAppContext>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = shared.config_snapshot();
        let theme = ThemeTokens::from_config(&cfg);
        let snapshot = shared.engine.snapshot();
        let mut speed_display = SpeedDisplay::default();
        speed_display.ingest(Instant::now(), &snapshot);

        let weak_for_url = cx.entity().downgrade();
        let url_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Paste or enter HTTP/HTTPS URL…", theme);
            let weak_submit = weak_for_url.clone();
            input.on_submit(move |_val, _window, app| {
                let _ = weak_submit.update(app, |main, cx| {
                    main.submit_url_bar(cx);
                });
            });
            input
        });

        let search_input = cx.new(|cx| TextInput::new(cx, "Filter by filename…", theme));
        cx.observe(&search_input, |_, _, cx| cx.notify()).detach();

        let weak_for_speed = cx.entity().downgrade();
        let custom_speed_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "MB/s (0 = ∞)", theme);
            let weak_submit = weak_for_speed.clone();
            input.on_submit(move |val, _window, app| {
                let _ = weak_submit.update(app, |main, cx| {
                    main.submit_custom_speed(&val, cx);
                });
            });
            input
        });

        let settings_view = cx.new(|cx| SettingsView::new(Arc::clone(&shared), theme, cx));
        // P2 #4: Re-render MainView whenever SettingsView calls `cx.notify()` (even while idle).
        cx.observe(&settings_view, |_, _, cx| cx.notify()).detach();

        cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_window_size(window, cx)
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if this.window_active {
                this.poll_clipboard(cx);
                // LG-008: snapshots arriving while inactive are stored but not painted;
                // repaint once on activation so nothing stale is shown.
                cx.notify();
            }
        })
        .detach();

        let shared_close = Arc::clone(&shared);
        window.on_window_should_close(cx, move |_window, _cx| {
            // Block the default WM_CLOSE destruction (return false): DefWindowProc would
            // destroy the HWND re-entrantly inside GPUI's window procedure, after which the
            // drop-path RevokeDragDrop(hwnd) fails and the OLE drop target keeps the
            // window's Rc<WindowsWindowInner> (and DirectX renderer) alive - measured as
            // ~16 MB and ~10 handles leaked per reopen. The mode watcher removes the window
            // through Window::remove_window(), which drops GPUI's Window and runs
            // RevokeDragDrop/DestroyWindow on the still-valid HWND (the minimize path).
            if shared_close.current_mode() == AppMode::Full {
                let behavior = shared_close.config_snapshot().close_behavior;
                let next = match behavior {
                    CloseBehavior::MinimizeToTray => AppMode::Tray,
                    CloseBehavior::Quit => AppMode::Quit,
                };
                shared_close.request_mode(next);
            }
            false
        });

        // Subscribe to 20 Hz engine snapshots.
        let mut rx = shared.engine.subscribe();
        let weak_self = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while rx.changed().await.is_ok() {
                let next_snap = rx.borrow().clone();
                let updated = weak_self.update(cx, |this, cx| {
                    let speed_changed = this.speed_display.ingest(Instant::now(), &next_snap);
                    if speed_changed {
                        let shown = this.speed_display.total();
                        this.push_speed_sample(shown);
                    }
                    // LG-008: membership scans run only when the id set changed, and
                    // completions are detected from the stats counter — a progress-only
                    // snapshot no longer walks every row twice at 20 Hz.
                    let membership_changed =
                        this.scanned_ids_revision != Some(next_snap.ids_revision);
                    if membership_changed {
                        for item in next_snap.items.iter() {
                            if this.seen_ids.insert(item.id) {
                                this.pending_taskbar_flash = true;
                            }
                            if matches!(item.status, DownloadStatus::Completed) {
                                this.seen_completed.insert(item.id);
                            }
                        }
                        this.scanned_ids_revision = Some(next_snap.ids_revision);
                    }
                    let newly_completed =
                        next_snap.stats.total_completed_count > this.last_completed_count;
                    if newly_completed {
                        this.last_completed_count = next_snap.stats.total_completed_count;
                    }
                    if newly_completed && next_snap.running_tasks == 0 && !next_snap.has_queued {
                        let act = this.shared.after_completion_action();
                        if matches!(
                            act,
                            AfterCompletionAction::Sleep | AfterCompletionAction::Shutdown
                        ) {
                            // Single-flight: the tray monitor may have armed it first.
                            this.shared.arm_power_countdown(act);
                        }
                        if this.power_countdown.is_none() && this.shared.power_countdown().is_some()
                        {
                            this.start_power_display(cx);
                        }
                    }
                    if let Some(countdown) = this.shared.power_countdown() {
                        this.power_countdown = Some((countdown.action, countdown.remaining_secs()));
                    }
                    let structural =
                        membership_changed || newly_completed || this.power_countdown.is_some();
                    let should_notify = main_snapshot_should_notify(
                        &this.snapshot,
                        &next_snap,
                        speed_changed,
                        structural,
                        this.window_active,
                    );
                    this.snapshot = next_snap;
                    if this.snapshot.ids_revision != this.pruned_ids_revision {
                        this.prune_removed_rows();
                        this.pruned_ids_revision = this.snapshot.ids_revision;
                    }
                    if should_notify {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Watch atomic AppMode transitions from Tray / IPC.
        let mut mode_rx = shared.subscribe_mode();
        cx.spawn_in(window, async move |_, window_cx| {
            loop {
                if *mode_rx.borrow() != AppMode::Full {
                    let _ = window_cx.update(|window, _| {
                        window.remove_window();
                    });
                    break;
                }
                if mode_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Watch for native titlebar Minimize (`_`) -> Zero-VRAM Tray.
        let shared_min = Arc::clone(&shared);
        cx.spawn_in(window, async move |_, window_cx| {
            let mut wait = MINIMIZE_POLL_INTERVAL;
            loop {
                window_cx.background_executor().timer(wait).await;
                let minimized = window_cx.update(|window, _| {
                    wait = if window.is_window_active() {
                        MINIMIZE_POLL_INTERVAL
                    } else {
                        MINIMIZE_IDLE_POLL_INTERVAL
                    };
                    hwnd_from_window(window).is_some_and(is_window_minimized)
                });
                match minimized {
                    Ok(true) => {
                        shared_min.request_mode(AppMode::Tray);
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        })
        .detach();

        // Clipboard sniffer: poll on a timer instead of reading the clipboard on every
        // render. The loop ends when the view is dropped (window closed / Tray mode).
        cx.spawn(async move |weak_self, cx| {
            loop {
                let Ok(wait) = weak_self.update(cx, |this, cx| {
                    this.poll_clipboard(cx);
                    if this.window_active {
                        CLIPBOARD_POLL_INTERVAL
                    } else {
                        CLIPBOARD_IDLE_POLL_INTERVAL
                    }
                }) else {
                    break;
                };
                cx.background_executor().timer(wait).await;
            }
        })
        .detach();

        let taskbar = TaskbarProgress::new().ok();
        let seen_ids = snapshot.items.iter().map(|i| i.id).collect();
        let seen_completed = snapshot
            .items
            .iter()
            .filter(|i| matches!(i.status, DownloadStatus::Completed))
            .map(|i| i.id)
            .collect();
        let pruned_ids_revision = snapshot.ids_revision;
        let initial_completed_count = snapshot.stats.total_completed_count;

        let mut this = Self {
            shared,
            focus_handle: cx.focus_handle(),
            url_input,
            search_input,
            custom_speed_input,
            settings_view,
            snapshot,
            status_filter: StatusFilter::All,
            show_settings: false,
            show_speed_menu: false,
            speed_menu_was_open: false,
            status_error: None,
            taskbar,
            last_taskbar_progress: None,
            pending_taskbar_flash: false,
            pruned_ids_revision,
            scanned_ids_revision: Some(pruned_ids_revision),
            last_completed_count: initial_completed_count,
            last_theme: theme,
            theme_cache: ThemeCache::default(),
            applied_frame: None,
            density: crate::config::Density::default(),
            seen_ids,
            hash_states: HashMap::new(),
            row_caches: HashMap::new(),
            speed_history: VecDeque::from(vec![0; SPARKLINE_SAMPLES]),
            speed_display,
            dismissed_clipboard: RecentSet::new(DISMISSED_CLIPBOARD_CAP),
            window_active: true,
            clipboard_busy: false,
            last_clipboard_seq: None,
            last_clipboard_fingerprint: None,
            last_clipboard_hash: None,
            clipboard_candidate: None,
            clipboard_listed_cache: None,
            last_copied_hash: None,
            speed_input_error: None,
            armed_delete: None,
            armed_epoch: 0,
            armed_clear_completed: false,
            clear_epoch: 0,
            size_save_epoch: 0,
            url_submit_epoch: 0,
            duplicate_prompt: None,
            seen_completed,
            power_countdown: None,
            focus_handles: HashMap::new(),
            zip_return_focus: None,
            settings_return_focus: None,
            pending_focus_restore: None,
            context_menu: None,
            context_menu_was_open: false,
            last_context_menu_id: None,
            zip_preview: ZipPreviewController::new(),
        };
        if this.shared.power_countdown().is_some() {
            this.start_power_display(cx);
        }
        // Put the caret in the intake field so Ctrl+V/Ctrl+F work without a first click.
        window.focus(&this.url_input.read(cx).focus_handle(cx));
        this
    }

    /// Mirrors the shared power countdown into the banner once per half second. Execution is
    /// owned by the tray monitor, so closing to Tray keeps the countdown alive.
    fn start_power_display(&mut self, cx: &mut Context<Self>) {
        self.power_countdown = self
            .shared
            .power_countdown()
            .map(|countdown| (countdown.action, countdown.remaining_secs()));
        cx.notify();
        cx.spawn(async move |weak_self, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let still_armed =
                    weak_self.update(cx, |this, cx| match this.shared.power_countdown() {
                        Some(countdown) => {
                            this.power_countdown =
                                Some((countdown.action, countdown.remaining_secs()));
                            cx.notify();
                            true
                        }
                        None => {
                            this.power_countdown = None;
                            cx.notify();
                            false
                        }
                    });
                if !matches!(still_armed, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn push_speed_sample(&mut self, bps: u64) {
        if self.speed_history.len() >= SPARKLINE_SAMPLES {
            self.speed_history.pop_front();
        }
        self.speed_history.push_back(bps);
    }

    fn verify_sha256(&mut self, id: DownloadId, path: PathBuf, cx: &mut Context<Self>) {
        self.hash_states.insert(id, HashVerifyState::Computing);
        cx.notify();

        // The clipboard is only ever read here (as the user-supplied expected digest); the computed
        // digest is shown in the row and copied only through the explicit Copy button. Both the
        // hash and the clipboard read run off the UI thread (RB-25).
        let last_copied = self.last_copied_hash.clone();
        cx.spawn(async move |weak_self, cx| {
            let (result, clip_text) = cx
                .background_executor()
                .spawn(async move {
                    let result = compute_sha256_hex(&path);
                    let clip_text = crate::io::win32_clipboard::read_text();
                    (result, clip_text)
                })
                .await;
            let clip_hash = usable_clipboard_hash(clip_text.as_deref(), last_copied.as_deref());

            let _ = weak_self.update(cx, |this, cx| {
                let computed = result.ok();
                let state = decide_hash_state(computed.as_deref(), clip_hash.as_deref());
                this.hash_states.insert(id, state);
                cx.notify();
            });
        })
        .detach();
    }

    /// Explicit user action: copy the full computed digest of row `id` to the clipboard.
    fn copy_hash(&mut self, id: DownloadId, cx: &mut Context<Self>) {
        if let Some(HashVerifyState::Computed(hex)) = self.hash_states.get(&id) {
            let hex = hex.as_str().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(hex.clone()));
            self.last_copied_hash = Some(hex);
            cx.notify();
        }
    }

    /// Starts one background clipboard read if none is in flight (RB-25).
    fn poll_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.clipboard_busy {
            return;
        }
        // P-11: `GetClipboardSequenceNumber` is a lock-free query; an unchanged clipboard skips
        // the executor spawn and `OpenClipboard` entirely. Sequence 0 (no access) always polls.
        let seq = crate::io::win32_clipboard::sequence_number();
        if seq != 0 && self.last_clipboard_seq == Some(seq) {
            return;
        }
        self.clipboard_busy = true;
        cx.spawn(async move |weak_self, cx| {
            let (attempt, seq_before) = cx
                .background_executor()
                .spawn(async {
                    let seq_before = crate::io::win32_clipboard::sequence_number();
                    let attempt = crate::io::win32_clipboard::read_clipboard();
                    (attempt, seq_before)
                })
                .await;
            let _ = weak_self.update(cx, |this, cx| {
                this.clipboard_busy = false;
                match attempt {
                    crate::io::win32_clipboard::ClipboardRead::Text(text) => {
                        this.last_clipboard_seq = Some(seq_before);
                        this.apply_clipboard_text(Some(text), cx);
                    }
                    crate::io::win32_clipboard::ClipboardRead::NoText => {
                        this.last_clipboard_seq = Some(seq_before);
                        this.apply_clipboard_text(None, cx);
                    }
                    crate::io::win32_clipboard::ClipboardRead::Unavailable => {
                        // Keep the previous sequence so the next poll retries a locked clipboard.
                    }
                }
            });
        })
        .detach();
    }

    fn apply_clipboard_text(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        let fingerprint = text.as_deref().map(clipboard_fingerprint);
        if fingerprint == self.last_clipboard_fingerprint {
            return;
        }
        // Only a bounded head is scanned for a candidate URL / digest, and
        // only those two results (plus the fingerprint) are retained.
        let scan = text.as_deref().map(clipboard_scan_prefix);
        self.clipboard_candidate = scan.and_then(detect_direct_download_url);
        self.last_clipboard_hash = scan.and_then(extract_sha256_from_text);
        self.last_clipboard_fingerprint = fingerprint;
        cx.notify();
    }

    /// Reads the clipboard off the UI thread and adds any URL it contains.
    fn paste_clipboard_urls(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak_self, cx| {
            let text = cx
                .background_executor()
                .spawn(async { crate::io::win32_clipboard::read_text() })
                .await;
            if let Some(text) = text {
                let _ = weak_self.update(cx, |this, cx| {
                    this.add_urls_from_text_async(&text, false, cx);
                });
            }
        })
        .detach();
    }

    fn dismiss_clipboard_url(&mut self, url: String, cx: &mut Context<Self>) {
        self.dismissed_clipboard.insert(url);
        cx.notify();
    }

    fn submit_custom_speed(&mut self, raw: &str, cx: &mut Context<Self>) {
        if raw.trim().is_empty() {
            self.speed_input_error = None;
            cx.notify();
            return;
        }
        match parse_speed_limit_mb(raw) {
            Ok(bps) => self.apply_speed_limit(bps, cx),
            Err(msg) => {
                self.speed_input_error = Some(msg);
                cx.notify();
            }
        }
    }

    fn on_delete_click(
        &mut self,
        id: DownloadId,
        is_completed: bool,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let armed = self
            .armed_delete
            .and_then(|(armed_id, disk)| (armed_id == id).then_some(disk));
        match delete_click_action(is_completed, shift, armed) {
            DeleteClick::Arm { delete_disk } => {
                self.armed_epoch = self.armed_epoch.wrapping_add(1);
                let epoch = self.armed_epoch;
                self.armed_delete = Some((id, delete_disk));
                cx.notify();
                cx.spawn(async move |weak_self, cx| {
                    cx.background_executor().timer(DELETE_ARM_TIMEOUT).await;
                    let _ = weak_self.update(cx, |this, cx| {
                        if this.armed_epoch == epoch && this.armed_delete.take().is_some() {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            DeleteClick::Remove { delete_disk } => {
                self.armed_delete = None;
                self.shared.engine.cancel_remove(id, delete_disk);
                cx.notify();
            }
        }
    }

    fn on_clear_completed_click(&mut self, cx: &mut Context<Self>) {
        match clear_click_action(self.armed_clear_completed) {
            ClearClick::Arm => {
                self.clear_epoch = self.clear_epoch.wrapping_add(1);
                let epoch = self.clear_epoch;
                self.armed_clear_completed = true;
                cx.notify();
                cx.spawn(async move |weak_self, cx| {
                    cx.background_executor().timer(DELETE_ARM_TIMEOUT).await;
                    let _ = weak_self.update(cx, |this, cx| {
                        if this.clear_epoch == epoch && this.armed_clear_completed {
                            this.armed_clear_completed = false;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            ClearClick::Clear => {
                self.armed_clear_completed = false;
                self.shared.engine.clear_completed();
                cx.notify();
            }
        }
    }

    fn control_handle(
        &mut self,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        let key = id.into();
        if let Some(handle) = self.focus_handles.get(&key) {
            return handle.clone();
        }
        let handle = cx.focus_handle().tab_stop(true);
        self.focus_handles.insert(key, handle.clone());
        handle
    }

    /// Drops per-row state for downloads removed since the previous snapshot. Without this the
    /// hash cache, seen sets and focus handles grow for the whole session.
    fn prune_removed_rows(&mut self) {
        let live: HashSet<DownloadId> = self.snapshot.items.iter().map(|item| item.id).collect();
        self.seen_ids.retain(|id| live.contains(id));
        self.seen_completed.retain(|id| live.contains(id));
        self.hash_states.retain(|id, _| live.contains(id));
        self.row_caches.retain(|id, _| live.contains(id));
        self.focus_handles
            .retain(|key, _| row_control_id(key).is_none_or(|id| live.contains(&id)));
        if self.armed_delete.is_some_and(|(id, _)| !live.contains(&id)) {
            self.armed_delete = None;
        }
        // With nothing completed left, a leftover armed state must not greet the next
        // completed row as already confirmed.
        if !self.snapshot.has_completed {
            self.armed_clear_completed = false;
        }
    }

    fn sync_taskbar_progress(&mut self, window: &Window) {
        let Some(hwnd) = hwnd_from_window(window) else {
            return;
        };

        if std::mem::take(&mut self.pending_taskbar_flash) {
            flash_taskbar_icon(hwnd);
        }

        let Some(ref taskbar) = self.taskbar else {
            return;
        };

        // P-10: compute the desired (state, permille) first and only issue the explorer COM
        // calls when it changed since the previous frame.
        let desired = if self.snapshot.active_count > 0 {
            (
                TaskbarProgressState::Normal,
                self.snapshot
                    .aggregate_progress
                    .map(|frac| (frac * 1000.0).round() as u64),
            )
        } else if self.snapshot.all_paused {
            (TaskbarProgressState::Paused, None)
        } else if self.snapshot.has_error {
            (TaskbarProgressState::Error, None)
        } else {
            (TaskbarProgressState::NoProgress, None)
        };
        let previous = self.last_taskbar_progress;
        if previous == Some(desired) {
            return;
        }
        let state_changed = previous.map(|(state, _)| state) != Some(desired.0);
        if state_changed {
            taskbar.set_state(hwnd, desired.0);
        }
        if let Some(value) = desired.1
            && (state_changed || previous.and_then(|(_, old)| old) != Some(value))
        {
            taskbar.set_value(hwnd, value, 1000);
        }
        self.last_taskbar_progress = Some(desired);
    }

    /// Adds URLs from user input. Both the single-URL duplicate probe
    /// (`find_existing_completed` runs `is_file()` disk I/O) and the batch intake
    /// itself (filename-collision probes in `add_downloads_batch_detailed`) run on
    /// the background executor (UI-A4 + LG-002); failures come back to the UI thread
    /// through the existing `status_error` / submit-outcome path. `update_input` is
    /// true only for the URL bar submit, which also applies the outcome to the field.
    fn add_urls_from_text_async(&mut self, text: &str, update_input: bool, cx: &mut Context<Self>) {
        let text = text.to_string();
        if update_input {
            self.url_submit_epoch = self.url_submit_epoch.wrapping_add(1);
        }
        let epoch = self.url_submit_epoch;
        let urls = extract_http_urls(&text);
        if urls.is_empty() {
            if !text.trim().is_empty() {
                self.status_error = Some("Enter a valid http:// or https:// URL.".to_string());
                cx.notify();
            }
            return;
        }
        if urls.len() != 1 {
            self.spawn_add_urls_from_text(text, false, update_input, epoch, cx);
            return;
        }
        let url = urls[0].clone();
        let probe_url = url.clone();
        let engine = Arc::clone(&self.shared.engine);
        cx.spawn(async move |weak, cx| {
            let existing = cx
                .background_executor()
                .spawn(async move { engine.find_existing_completed(&probe_url) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if update_input && this.url_submit_epoch != epoch {
                    return;
                }
                if let Some(existing) = existing {
                    this.duplicate_prompt = Some((existing, url));
                    this.status_error = None;
                    if update_input {
                        this.clear_submitted_url_if_unchanged(&text, cx);
                    }
                    cx.notify();
                    return;
                }
                this.spawn_add_urls_from_text(text, false, update_input, epoch, cx);
            });
        })
        .detach();
    }

    /// Forced add from the duplicate prompt's "Download again" action: skips the
    /// duplicate lookup by design, but still runs filename-collision probes and
    /// intake off the UI thread like every other add path (LG-002).
    fn add_urls_forced_async(&mut self, text: &str, cx: &mut Context<Self>) {
        let epoch = self.url_submit_epoch;
        self.spawn_add_urls_from_text(text.to_string(), true, false, epoch, cx);
    }

    /// Spawns the batch intake (one reserved-name set, one publish) on the
    /// background executor and applies the per-URL failures on the UI thread.
    fn spawn_add_urls_from_text(
        &mut self,
        text: String,
        force_duplicate: bool,
        update_input: bool,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        let urls = extract_http_urls(&text);
        if urls.is_empty() {
            if !text.trim().is_empty() {
                self.status_error = Some("Enter a valid http:// or https:// URL.".to_string());
                cx.notify();
            }
            return;
        }
        self.duplicate_prompt = None;
        let expected_sha = expected_hash_for_urls(
            urls.len(),
            self.last_clipboard_hash.as_deref(),
            self.last_copied_hash.as_deref(),
        );
        let engine = Arc::clone(&self.shared.engine);
        // Batch intake (one reserved-name set, one publish) instead of a
        // singular add per URL, which rebuilt the reserved set O(n) each.
        let requests: Vec<AddDownloadRequest> = urls
            .iter()
            .map(|url| AddDownloadRequest {
                url: url.to_string(),
                expected_sha256: expected_sha.clone(),
                force_duplicate,
                ..Default::default()
            })
            .collect();
        let submitted = update_input.then_some(text);
        cx.spawn(async move |weak, cx| {
            let results = cx
                .background_executor()
                .spawn(async move { engine.add_downloads_batch_detailed(requests) })
                .await;
            let failed: Vec<(String, String)> = results
                .into_iter()
                .filter_map(|(url, result)| result.err().map(|err| (url, err.to_string())))
                .collect();
            let _ = weak.update(cx, |this, cx| {
                if update_input && this.url_submit_epoch != epoch {
                    return;
                }
                this.status_error = match failed.as_slice() {
                    [] => None,
                    [(_, err)] => Some(err.clone()),
                    [(_, err), rest @ ..] => Some(format!("{err} (+{} more failed)", rest.len())),
                };
                if let Some(submitted) = submitted.as_deref() {
                    let failed_urls = failed.iter().map(|(url, _)| url.clone()).collect();
                    this.apply_submit_outcome(submitted, failed_urls, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_submitted_url_if_unchanged(&mut self, submitted: &str, cx: &mut Context<Self>) {
        if self.url_input.read(cx).text().trim() == submitted.trim() {
            self.url_input.update(cx, |input, cx| input.clear(cx));
        }
    }

    /// Applies the per-URL batch outcome to the URL bar: clear it when every URL
    /// was queued, or keep only the failed URLs so a resubmit cannot re-add the rest.
    fn apply_submit_outcome(
        &mut self,
        submitted: &str,
        failed: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        // Keep whatever the user typed while the duplicate probe/add ran.
        if self.url_input.read(cx).text().trim() != submitted.trim() {
            return;
        }
        if failed.is_empty() {
            self.url_input.update(cx, |input, cx| input.clear(cx));
        } else {
            let remaining = failed.join(" ");
            self.url_input
                .update(cx, |input, cx| input.set_text(remaining, cx));
        }
    }

    fn submit_url_bar(&mut self, cx: &mut Context<Self>) {
        let text = self.url_input.read(cx).text().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.add_urls_from_text_async(&text, true, cx);
    }

    fn on_main_paste(&mut self, _: &MainPaste, _: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        self.paste_clipboard_urls(cx);
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            self.show_settings = false;
            cx.notify();
        }
        cx.focus_view(&self.search_input, window);
    }

    fn on_close_overlay(&mut self, _: &CloseOverlay, _: &mut Window, cx: &mut Context<Self>) {
        if self.zip_preview.current().is_some() {
            self.close_zip_preview(cx);
        } else if let Some(menu) = self.context_menu.take() {
            if let Some(handle) = self
                .row_caches
                .get(&menu.id)
                .and_then(|cache| cache.toggle_handle.clone())
            {
                self.pending_focus_restore = Some(handle);
            }
        } else if self.show_speed_menu {
            self.show_speed_menu = false;
            self.speed_input_error = None;
            let handle = self.control_handle("speed-pill", cx);
            self.pending_focus_restore = Some(handle);
        } else if self.duplicate_prompt.is_some() {
            let handle = self.url_input.read(cx).focus_handle(cx);
            self.pending_focus_restore = Some(handle);
            self.duplicate_prompt = None;
        } else if self.power_countdown.is_some() {
            let handle = self.url_input.read(cx).focus_handle(cx);
            self.pending_focus_restore = Some(handle);
            self.shared.cancel_power_countdown();
            self.shared
                .set_after_completion_action(AfterCompletionAction::None);
            self.power_countdown = None;
        } else if let Some((url, _)) = self.clipboard_candidate.clone() {
            let handle = self.url_input.read(cx).focus_handle(cx);
            self.pending_focus_restore = Some(handle);
            self.dismiss_clipboard_url(url, cx);
        } else {
            return;
        }
        cx.notify();
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
    }

    fn toggle_after_hook(&mut self, cx: &mut Context<Self>) {
        let next = match self.shared.after_completion_action() {
            AfterCompletionAction::None => AfterCompletionAction::OpenFolder,
            AfterCompletionAction::OpenFolder => AfterCompletionAction::Sleep,
            AfterCompletionAction::Sleep => AfterCompletionAction::Shutdown,
            AfterCompletionAction::Shutdown => AfterCompletionAction::None,
        };
        // Changing the hook cancels any countdown armed for the old one.
        self.shared.cancel_power_countdown();
        self.power_countdown = None;
        self.shared.set_after_completion_action(next);
        cx.notify();
    }

    fn toggle_focus_mode(&mut self, cx: &mut Context<Self>) {
        self.shared.toggle_focus_mode();
        self.show_speed_menu = false;
        self.speed_input_error = None;
        // Closing via the pill's mode toggle restores focus like every
        // other speed-menu close path.
        let handle = self.control_handle("speed-pill", cx);
        self.pending_focus_restore = Some(handle);
        cx.notify();
    }

    fn toggle_speed_menu(&mut self, cx: &mut Context<Self>) {
        self.show_speed_menu = !self.show_speed_menu;
        self.speed_input_error = None;
        if !self.show_speed_menu {
            let handle = self.control_handle("speed-pill", cx);
            self.pending_focus_restore = Some(handle);
        }
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_return_focus = self
            .focus_handles
            .get(&gpui::SharedString::from("settings-btn"))
            .cloned();
        self.show_settings = true;
        let handle = self.settings_view.read(cx).panel_focus();
        window.focus(&handle);
        cx.notify();
    }

    /// Opens the Remote-ZIP picker and inspects `item` on the engine runtime.
    fn open_zip_preview(
        &mut self,
        item: Arc<DownloadItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url = item.url.clone();
        let display_name = item.filename.clone();
        let headers = remote_zip_headers(&item, &url);
        // Prune before open() replaces the preview (afterwards the old
        // entry count is gone and the prune would remove nothing).
        self.prune_zip_handles();
        let (request_id, cancel_rx) =
            self.zip_preview
                .open(url.clone(), display_name, headers.clone());
        self.context_menu = None;
        self.zip_return_focus = self.row_caches.get(&item.id).and_then(|cache| {
            cache
                .open_handle
                .clone()
                .or_else(|| cache.toggle_handle.clone())
        });
        // Land keyboard focus inside the picker so Tab reaches entries and
        // actions immediately instead of cycling the controls behind it.
        let close_handle = self.control_handle("zip-close-btn", cx);
        window.focus(&close_handle);
        let engine = Arc::clone(&self.shared.engine);
        let rt = engine.runtime_handle();
        let task = cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    rt.block_on(async move {
                        engine.inspect_remote_zip(&url, &headers, &cancel_rx).await
                    })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if !this.zip_preview.is_current(request_id) {
                    return;
                }
                if let Some(state) = this.zip_preview.current_mut() {
                    state.loading = false;
                    match result {
                        Ok(index) => {
                            state.selected = index
                                .entries
                                .iter()
                                .enumerate()
                                .filter(|(_, entry)| entry.is_selectable())
                                .map(|(index, _)| index)
                                .collect();
                            state.entries = index.entries;
                            state.validator = index.validator;
                        }
                        Err(err) => state.error = Some(err),
                    }
                }
                cx.notify();
            });
        });
        if let Some(state) = self.zip_preview.current_mut() {
            state.inspect_task = Some(task);
        }
        cx.notify();
    }

    fn toggle_zip_entry(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(state) = self.zip_preview.current_mut() {
            state.toggle(index);
        }
        cx.notify();
    }

    fn select_all_zip_entries(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.zip_preview.current_mut() {
            state.select_all();
        }
        cx.notify();
    }

    fn select_no_zip_entries(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.zip_preview.current_mut() {
            state.selected.clear();
        }
        cx.notify();
    }

    fn extract_selected_zip_entries(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.zip_preview.current_mut() else {
            return;
        };
        if state.loading || state.extracting {
            return;
        }
        let entries = state.selected_entries();
        if entries.is_empty() {
            state.error = Some("Select at least one file to extract.".to_string());
            cx.notify();
            return;
        }

        let url = state.url.clone();
        let headers = state.headers.clone();
        let validator = state.validator.clone();
        let request_id = state.request_id;
        let cancel_rx = state.cancel_receiver();
        let zip_name = if state.display_name.trim().is_empty() {
            "archive.zip".to_string()
        } else {
            state.display_name.clone()
        };
        state.extracting = true;
        state.error = None;
        state.result = None;

        let stem = std::path::Path::new(&zip_name)
            .file_stem()
            .map(|stem| sanitize_windows_filename(&stem.to_string_lossy()))
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| "archive".to_string());
        let dest_root = self.shared.config_snapshot().download_dir.join(stem);

        let engine = Arc::clone(&self.shared.engine);
        let rt = engine.runtime_handle();
        let task = cx.spawn(async move |weak, cx| {
            let dest_for_result = dest_root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    rt.block_on(async move {
                        engine
                            .extract_remote_zip_entries(
                                &url,
                                &headers,
                                &cancel_rx,
                                &entries,
                                validator.as_deref(),
                                dest_root,
                            )
                            .await
                    })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if !this.zip_preview.is_current(request_id) {
                    return;
                }
                if let Some(state) = this.zip_preview.current_mut() {
                    state.extracting = false;
                    match result {
                        Ok(paths) => {
                            state.result = Some(format!(
                                "Extracted {} file(s) to {}",
                                paths.len(),
                                dest_for_result.display()
                            ));
                        }
                        Err(err) => state.error = Some(err),
                    }
                }
                cx.notify();
            });
        });
        if let Some(state) = self.zip_preview.current_mut() {
            state.extract_task = Some(task);
        }
        cx.notify();
    }

    fn close_zip_preview(&mut self, cx: &mut Context<Self>) {
        self.prune_zip_handles();
        self.zip_preview.close();
        let handle = self
            .zip_return_focus
            .take()
            .unwrap_or_else(|| self.url_input.read(cx).focus_handle(cx));
        self.pending_focus_restore = Some(handle);
        cx.notify();
    }

    fn prune_zip_handles(&mut self) {
        // Prefix-based: handles beyond the current entry count (open-over-
        // open) must go too, not just indices below the old count.
        self.focus_handles
            .retain(|key, _| !key.starts_with("zip-entry-"));
    }

    fn run_empty_action(&mut self, cx: &mut Context<Self>) {
        if self.snapshot.items.is_empty() {
            self.paste_clipboard_urls(cx);
        } else {
            self.status_filter = StatusFilter::All;
            self.search_input
                .update(cx, |input, cx| input.set_text(String::new(), cx));
            cx.notify();
        }
    }

    /// Persists the restored (non-maximized) window size shortly after the user stops resizing.
    fn remember_window_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_maximized()
            || window.is_fullscreen()
            || hwnd_from_window(window).is_some_and(is_window_minimized)
        {
            return;
        }
        let logical = window.window_bounds().get_bounds().size;
        let (w, h) = (
            f32::from(logical.width).round(),
            f32::from(logical.height).round(),
        );
        if !w.is_finite() || !h.is_finite() || w < 1.0 || h < 1.0 {
            return;
        }
        let wanted = MainWindowSize {
            width: w as u32,
            height: h as u32,
        }
        .clamped();
        if self.shared.config_snapshot().main_window_size == Some(wanted) {
            return;
        }
        self.size_save_epoch += 1;
        let epoch = self.size_save_epoch;
        let shared = Arc::clone(&self.shared);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(600))
                .await;
            let still_latest = this
                .update(cx, |this, _| this.size_save_epoch == epoch)
                .unwrap_or(false);
            if still_latest {
                shared.update_config(|cfg| cfg.main_window_size = Some(wanted));
            }
        })
        .detach();
    }

    fn update_row_url(&mut self, id: DownloadId, cx: &mut Context<Self>) {
        let raw = self.url_input.read(cx).text().trim().to_string();
        if raw.is_empty() {
            self.status_error =
                Some("Paste the new URL in the bar above, then click Update URL.".to_string());
            cx.notify();
            return;
        }
        // Relinking rewrites the resume metadata (with fsync), so it stays off the UI thread.
        let engine = Arc::clone(&self.shared.engine);
        let submitted = raw.clone();
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { engine.update_url(id, raw) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        // Keep whatever the user typed in the meantime.
                        if this.url_input.read(cx).text().trim() == submitted {
                            this.url_input
                                .update(cx, |input, cx| input.set_text(String::new(), cx));
                        }
                        this.status_error = None;
                    }
                    Err(err) => this.status_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        let paths = paths.paths().to_vec();
        if paths.is_empty() {
            return;
        }
        // RB-26: a dropped `.url` file is opened and read (up to 64 KiB each); parse it on the
        // background executor so a drop from a slow or network folder cannot freeze the window.
        cx.spawn(async move |weak, cx| {
            let urls = cx
                .background_executor()
                .spawn(async move { extract_urls_from_external_paths(&paths) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                for url in urls {
                    this.add_urls_from_text_async(&url, false, cx);
                }
            });
        })
        .detach();
    }

    fn apply_speed_limit(&mut self, bps: u64, cx: &mut Context<Self>) {
        self.shared.set_manual_speed_limit(bps);
        self.show_speed_menu = false;
        self.speed_input_error = None;
        let handle = self.control_handle("speed-pill", cx);
        self.pending_focus_restore = Some(handle);
        cx.notify();
    }

    fn render_download_row(
        &mut self,
        // Snapshot rows are already `Arc`-shared (LG-005), so the caller threads the
        // row `Arc` in and the completed-row click closures below clone the `Arc`
        // (refcount only) instead of cloning the target `PathBuf` per render.
        item: &Arc<DownloadItem>,
        view: RowView<'_>,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let shared = Arc::clone(&self.shared);
        let RowView {
            shown_speed_bps,
            show_segments,
            hash_state,
            delete_armed,
            now_unix,
        } = view;
        let id = item.id;
        let is_completed = item.status.is_terminal();
        let is_running = item.status.is_active();
        let is_queued = matches!(item.status, DownloadStatus::Queued);
        // Post-processing cannot be relinked or deleted, but its toggle explicitly cancels
        // the remaining hash/extract steps (LG-001/LG-005).
        let is_finalizing = matches!(item.status, DownloadStatus::Finalizing);
        let show_copy_hash = matches!(hash_state, Some(HashVerifyState::Computed(_)));

        // WHY: Only create the per-row focus handles for buttons this row actually shows; the
        // list repaints at 20 Hz and eagerly formatting all ten IDs dominated the frame. P-15:
        // the IDs, tooltip filename and handles are cached per row, so the steady repaint only
        // looks the entry up by DownloadId instead of formatting/looking up those IDs. P-21:
        // status text is cached by its inputs too; the SHA chip label when shown still formats
        // per visible row.
        let controls = row_controls(&item.status, item.had_cookies, show_copy_hash);
        // Copy the schedule summary into locals before mutably borrowing `row_caches`.
        let schedule_waiting = self.snapshot.schedule_waiting;
        let schedule_start_hour = self.snapshot.schedule_start_hour;
        let cache = self
            .row_caches
            .entry(id)
            .or_insert_with(|| RowIdCache::new(id, &item.filename));
        if cache.filename.as_str() != item.filename.as_str() {
            cache.filename = SharedString::new(item.filename.as_str());
        }
        let open_handle = controls
            .open
            .then(|| row_focus_handle(&mut cache.open_handle, cx));
        let sha_handle = controls
            .sha
            .then(|| row_focus_handle(&mut cache.sha_handle, cx));
        let copy_handle = controls
            .copy
            .then(|| row_focus_handle(&mut cache.copy_handle, cx));
        let reveal_handle = controls
            .reveal
            .then(|| row_focus_handle(&mut cache.reveal_handle, cx));
        let next_handle = controls
            .next
            .then(|| row_focus_handle(&mut cache.next_handle, cx));
        let now_handle = controls
            .start_now
            .then(|| row_focus_handle(&mut cache.now_handle, cx));
        let reauth_handle = controls
            .reauth
            .then(|| row_focus_handle(&mut cache.reauth_handle, cx));
        let url_handle = controls
            .update_url
            .then(|| row_focus_handle(&mut cache.url_handle, cx));
        let toggle_handle = controls
            .toggle
            .then(|| row_focus_handle(&mut cache.toggle_handle, cx));
        let delete_handle = controls
            .delete
            .then(|| row_focus_handle(&mut cache.delete_handle, cx));
        // Clone the cached IDs out before the rest of the render uses `self` again; SharedString
        // clones are refcount bumps and allocate nothing.
        let row_id = cache.row_id.clone();
        let row_filename_id = cache.row_filename_id.clone();
        let row_status_id = cache.row_status_id.clone();
        let open_id = cache.open_id.clone();
        let sha_id = cache.sha_id.clone();
        let copy_id = cache.copy_id.clone();
        let reveal_id = cache.reveal_id.clone();
        let next_id = cache.next_id.clone();
        let now_id = cache.now_id.clone();
        let reauth_id = cache.reauth_id.clone();
        let url_id = cache.url_id.clone();
        let toggle_id = cache.toggle_id.clone();
        let delete_id = cache.delete_id.clone();
        // P-21: reuse the cached status text when its inputs are unchanged; only a cache miss
        // builds the string (and clones error strings into the captured key).
        let status_matches = cache.status_key.as_ref().is_some_and(|key| {
            key.matches(
                item,
                shown_speed_bps,
                schedule_waiting,
                schedule_start_hour,
                now_unix,
            )
        });
        if !status_matches {
            cache.status_text = SharedString::from(row_status_text(
                item,
                shown_speed_bps,
                schedule_waiting,
                schedule_start_hour,
                now_unix,
            ));
            cache.status_key = Some(RowStatusCache::capture(
                item,
                shown_speed_bps,
                schedule_waiting,
                schedule_start_hour,
                now_unix,
            ));
        }
        let status_text = cache.status_text.clone();
        let filename = cache.filename.clone();
        let progress = item.progress_fraction().unwrap_or(0.0);
        let pct_width = (progress * 100.0).clamp(0.0, 100.0);

        // The accent only depends on the status (and a present extract error), never on text.
        let accent_color = match &item.status {
            DownloadStatus::Queued => theme.text_muted,
            DownloadStatus::Probing => theme.accent,
            DownloadStatus::Downloading => theme.accent,
            DownloadStatus::Paused => theme.warning,
            DownloadStatus::Finalizing => theme.accent,
            DownloadStatus::Completed => {
                if item.extract_error.is_some() {
                    theme.warning
                } else {
                    theme.success
                }
            }
            DownloadStatus::Failed { .. } => theme.danger,
        };

        let progress_bar = if is_completed {
            // The status line already says "Completed"; a full green bar is just noise.
            div().w_full().h(px(4.0)).into_any_element()
        } else if show_segments && item.segment_progress.len() > 1 {
            div()
                .flex()
                .w_full()
                .h(px(4.0))
                .gap(px(2.0))
                .children(item.segment_progress.iter().map(|frac| {
                    let seg_pct = (frac * 100.0).clamp(0.0, 100.0);
                    div()
                        .flex_1()
                        .h_full()
                        .rounded_sm()
                        .bg(theme.progress_track)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(seg_pct / 100.0))
                                .bg(accent_color),
                        )
                }))
                .into_any_element()
        } else {
            div()
                .w_full()
                .h(px(4.0))
                .rounded_sm()
                .bg(theme.progress_track)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(pct_width / 100.0))
                        .bg(accent_color),
                )
                .into_any_element()
        };

        let compact = self.density == crate::config::Density::Compact;
        // A hairline list on the window surface instead of a card per row: same-tone rows are
        // separated by a line and lit on hover. `uniform_list` needs every row to be equally
        // tall, so a completed row keeps its (invisible) 4 px progress slot.
        div()
            .id(row_id)
            .flex()
            .flex_col()
            .gap(px(if compact { 2.0 } else { 3.0 }))
            .px_3()
            .py(px(if compact { 4.0 } else { 8.0 }))
            .border_b_1()
            .border_color(theme.hairline)
            .hover(|s| s.bg(theme.surface))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    // Build every item's focus handle up front (render only
                    // borrows the menu, so it cannot create them there) and
                    // focus the first item: Tab/Enter then operate the menu
                    // like the row buttons, Escape restores (AR-043).
                    let mut handles: HashMap<&'static str, FocusHandle> = HashMap::new();
                    for key in [
                        "ctx-open",
                        "ctx-reveal",
                        "ctx-copy-hash",
                        "ctx-sha",
                        "ctx-toggle",
                        "ctx-start-now",
                        "ctx-update-url",
                        "ctx-cancel-post",
                        "ctx-reveal-part",
                        "ctx-inspect-zip",
                        "ctx-copy-url",
                        "ctx-remove",
                    ] {
                        handles.insert(key, this.control_handle(key, cx));
                    }
                    let first = this
                        .snapshot
                        .items
                        .iter()
                        .find(|i| i.id == id)
                        .map(|i| {
                            if matches!(i.status, DownloadStatus::Completed) {
                                "ctx-open"
                            } else if matches!(i.status, DownloadStatus::Finalizing) {
                                "ctx-cancel-post"
                            } else {
                                "ctx-toggle"
                            }
                        })
                        .unwrap_or("ctx-toggle");
                    if let Some(handle) = handles.get(first).cloned() {
                        this.pending_focus_restore = Some(handle);
                    }
                    this.last_context_menu_id = Some(id);
                    this.context_menu = Some(RowContextMenu {
                        id,
                        position: ev.position,
                        handles,
                    });
                    this.show_speed_menu = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text_primary)
                            .line_clamp(1).text_ellipsis()
                            .id(row_filename_id).tooltip(text_tooltip(theme, filename.clone()))
                            .child(filename),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(is_completed, |el| {
                                let (Some(open_handle), Some(sha_handle), Some(reveal_handle)) = (
                                    open_handle.as_ref(),
                                    sha_handle.as_ref(),
                                    reveal_handle.as_ref(),
                                ) else {
                                    return el;
                                };
                                // P-17: compute the SHA chip label/color only when a completed
                                // row actually renders the chip; active/queued rows no longer
                                // allocate a label string per repaint.
                                let (sha_label, sha_color) = match hash_state {
                                    Some(HashVerifyState::Computing) => {
                                        ("Hashing…".to_string(), theme.text_muted)
                                    }
                                    Some(HashVerifyState::Verified) => {
                                        ("✓ Verified".to_string(), theme.success)
                                    }
                                    Some(HashVerifyState::Mismatch) => {
                                        ("✗ Mismatch".to_string(), theme.danger)
                                    }
                                    Some(HashVerifyState::Computed(h)) => {
                                        let short: String = h.chars().take(8).collect();
                                        (format!("SHA: {short}…"), theme.accent)
                                    }
                                    Some(HashVerifyState::Error) => {
                                        ("Hash Err".to_string(), theme.danger)
                                    }
                                    None => match (item.sha256_error.as_deref(), item.sha256_verified)
                                    {
                                        // The check was requested but could not run (deleted/locked
                                        // file, worker failure): show the failure instead of the
                                        // neutral "SHA256" chip (P3-6).
                                        (Some(_), _) => ("Hash failed".to_string(), theme.danger),
                                        (None, Some(true)) => {
                                            ("✓ Verified".to_string(), theme.success)
                                        }
                                        (None, Some(false)) => {
                                            ("✗ Mismatch".to_string(), theme.danger)
                                        }
                                        (None, None) => {
                                            ("SHA256".to_string(), theme.text_primary)
                                        }
                                    },
                                };
                                let open_row = Arc::clone(item);
                                let open_row_key = Arc::clone(item);
                                let reveal_row = Arc::clone(item);
                                let reveal_row_key = Arc::clone(item);
                                let hash_row = Arc::clone(item);
                                let hash_row_key = Arc::clone(item);
                                el.child(focus_button(
                                    row_button(
                                        theme,
                                        open_id.clone(),
                                        "Open",
                                    )
                                    .text_color(theme.accent_text)
                                    .on_click(move |_, _, _| {
                                        shell::open_file(open_row.target_path.clone());
                                    }),
                                    open_handle,
                                    open_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| {
                                        shell::open_file(open_row_key.target_path.clone());
                                    },
                                ))
                                .child(focus_button(
                                    row_button(
                                        theme,
                                        sha_id.clone(),
                                        SharedString::from(sha_label),
                                    )
                                    .text_color(sha_color)
                                    .when_some(item.sha256_error.clone(), |el, error| {
                                        el.tooltip(text_tooltip(theme, error))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.verify_sha256(id, hash_row.target_path.clone(), cx);
                                    })),
                                    sha_handle,
                                    sha_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |this, cx| {
                                        this.verify_sha256(id, hash_row_key.target_path.clone(), cx)
                                    },
                                ))
                                .when(show_copy_hash, |el| {
                                    let Some(copy_handle) = copy_handle.as_ref() else {
                                        return el;
                                    };
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            copy_id.clone(),
                                            "Copy hash",
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_hash(id, cx);
                                        })),
                                        copy_handle,
                                        copy_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |this, cx| this.copy_hash(id, cx),
                                    ))
                                })
                                .child(focus_button(
                                    row_button(
                                        theme,
                                        reveal_id.clone(),
                                        "Reveal",
                                    )
                                    .on_click(move |_, _, _| {
                                        shell::reveal(reveal_row.target_path.clone());
                                    }),
                                    reveal_handle,
                                    reveal_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| {
                                        shell::reveal(reveal_row_key.target_path.clone());
                                    },
                                ))
                            })
                            .when(!is_completed && !is_finalizing, |el| {
                                let Some(toggle_handle) = toggle_handle.as_ref() else {
                                    return el;
                                };
                                let shared_start = Arc::clone(&shared);
                                let shared_pause = Arc::clone(&shared);
                                let shared_pause_key = Arc::clone(&shared);
                                el.when(is_queued, |el| {
                                    let (Some(next_handle), Some(now_handle)) =
                                        (next_handle.as_ref(), now_handle.as_ref())
                                    else {
                                        return el;
                                    };
                                    let shared_next = Arc::clone(&shared_start);
                                    let shared_next_key = Arc::clone(&shared_start);
                                    let shared_now = Arc::clone(&shared_start);
                                    let shared_now_key = Arc::clone(&shared_start);
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            next_id.clone(),
                                            "Next",
                                        )
                                        .on_click(move |_, _, _| {
                                            shared_next.engine.download_next(id);
                                        }),
                                        next_handle,
                                        next_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |_, _| {
                                            shared_next_key.engine.download_next(id);
                                        },
                                    ))
                                    .child(focus_button(
                                        row_button(
                                            theme,
                                            now_id.clone(),
                                            "Start now",
                                        )
                                        .text_color(theme.accent_text)
                                        .on_click(move |_, _, _| {
                                            shared_now.engine.start_now(id);
                                        }),
                                        now_handle,
                                        now_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |_, _| {
                                            shared_now_key.engine.start_now(id);
                                        },
                                    ))
                                })
                                .when(controls.reauth, |el| {
                                    let Some(reauth_handle) = reauth_handle.as_ref() else {
                                        return el;
                                    };
                                    // P-16: only auth-failed rows need the reauth URL; the
                                    // common render path no longer clones referrer/url per row.
                                    let browser_url = item
                                        .referrer
                                        .clone()
                                        .unwrap_or_else(|| item.url.clone());
                                    let browser_url_key = browser_url.clone();
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            reauth_id.clone(),
                                            "Re-auth",
                                        )
                                        .text_color(theme.warning)
                                        .on_click(move |_, _, _| {
                                            shell::open_url(
                                                browser_url.clone(),
                                            );
                                        }),
                                        reauth_handle,
                                        reauth_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |_, _| {
                                            shell::open_url(
                                                browser_url_key.clone(),
                                            );
                                        },
                                    ))
                                })
                                .when(!is_running && !is_queued, |el| {
                                    let Some(url_handle) = url_handle.as_ref() else {
                                        return el;
                                    };
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            url_id.clone(),
                                            "Update URL",
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.update_row_url(id, cx);
                                        })),
                                        url_handle,
                                        url_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |this, cx| this.update_row_url(id, cx),
                                    ))
                                })
                                .child(focus_button(
                                    {
                                        let toggle = toggle_action(is_running, is_queued);
                                        let label = match toggle {
                                            ToggleAction::Pause => "Pause",
                                            ToggleAction::Resume => "Resume",
                                        };
                                        row_button(
                                            theme,
                                            toggle_id.clone(),
                                            label,
                                        )
                                        .on_click(move |_, _, _| match toggle {
                                            ToggleAction::Pause => shared_pause.engine.pause(id),
                                            ToggleAction::Resume => shared_pause.engine.resume(id),
                                        })
                                    },
                                    toggle_handle,
                                    toggle_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| match toggle_action(is_running, is_queued) {
                                        ToggleAction::Pause => shared_pause_key.engine.pause(id),
                                        ToggleAction::Resume => shared_pause_key.engine.resume(id),
                                    },
                                ))
                            })
                            .when(is_finalizing, |el| {
                                let Some(toggle_handle) = toggle_handle.as_ref() else {
                                    return el;
                                };
                                let shared_cancel = Arc::clone(&shared);
                                let shared_cancel_key = Arc::clone(&shared);
                                el.child(focus_button(
                                    row_button(
                                        theme,
                                        toggle_id.clone(),
                                        "Cancel",
                                    )
                                    .tooltip(text_tooltip(
                                        theme,
                                        "Cancel SHA-256 check / extraction, keep the file",
                                    ))
                                    .on_click(move |_, _, _| {
                                        shared_cancel.engine.cancel_post_processing(id)
                                    }),
                                    toggle_handle,
                                    toggle_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| {
                                        shared_cancel_key.engine.cancel_post_processing(id)
                                    },
                                ))
                            })
                            .when(!is_finalizing, |el| {
                                let Some(delete_handle) = delete_handle.as_ref() else {
                                    return el;
                                };
                                el.child(focus_button(
                                    {
                                        if delete_armed {
                                            row_button(theme, delete_id.clone(), "Confirm delete")
                                                .text_color(theme.danger)
                                                .border_color(theme.danger)
                                        } else {
                                            row_icon_button(
                                                theme,
                                                delete_id.clone(),
                                                "icons/close.svg",
                                                theme.text_muted,
                                            )
                                        }
                                        .on_click(cx.listener(
                                            move |this, event: &gpui::ClickEvent, _, cx| {
                                                let shift = event.modifiers().shift;
                                                this.on_delete_click(id, is_completed, shift, cx);
                                            },
                                        ))
                                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                            // Leaving the armed button disarms it.
                                            if !*hovered && this.armed_delete.is_some_and(|(armed_id, _)| armed_id == id) {
                                                this.armed_delete = None;
                                                cx.notify();
                                            }
                                        }))
                                        .tooltip(text_tooltip(
                                            theme,
                                            if delete_armed {
                                                "Click again to confirm"
                                            } else if is_completed {
                                                "Remove from list (Shift+click also deletes the file)"
                                            } else {
                                                "Cancel and remove this download"
                                            },
                                        ))
                                    },
                                    delete_handle,
                                    delete_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |this, cx| this.on_delete_click(id, is_completed, false, cx),
                                ))
                            }),
                    ),
            )
            .child(progress_bar)
            .child(tnum(
                div()
                    .text_size(px(13.0))
                    .text_color(if matches!(item.status, DownloadStatus::Failed { .. }) {
                        theme.danger
                    } else {
                        theme.text_muted
                    })
                    .line_clamp(1).text_ellipsis()
                    .id(row_status_id).tooltip(text_tooltip(theme, status_text.clone()))
                    .child(status_text),
            ))
    }
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Context-menu close by activation (Escape sets its own restore):
        // return focus to the row toggle, mirroring the Escape path.
        if self.context_menu_was_open && self.context_menu.is_none() {
            self.context_menu_was_open = false;
            if self.pending_focus_restore.is_none()
                && let Some(id) = self.last_context_menu_id
                && let Some(handle) = self
                    .row_caches
                    .get(&id)
                    .and_then(|cache| cache.toggle_handle.clone())
            {
                self.pending_focus_restore = Some(handle);
            }
        } else if self.context_menu.is_some() {
            self.context_menu_was_open = true;
        }
        if let Some(handle) = self.pending_focus_restore.take() {
            window.focus(&handle);
        }
        self.sync_taskbar_progress(window);

        let cfg = self.shared.config_arc();
        let theme = self.theme_cache.get(&cfg);
        self.density = cfg.density;
        let frame = (cfg.main_backdrop, theme.is_dark);
        if self.applied_frame != Some(frame)
            && let Some(hwnd) = hwnd_from_window(window)
        {
            set_immersive_dark_mode(hwnd, theme.is_dark);
            // A transparent GPUI surface is only requested while a material is active: with the
            // default opaque surface DWM has nothing to show through.
            use crate::config::MiniBackdrop;
            use gpui::WindowBackgroundAppearance as Bg;
            // Acrylic uses GPUI's blur-behind accent. Mica is a DWM system backdrop, which only
            // shows through client pixels once the frame is extended over the client area.
            window.set_background_appearance(match cfg.main_backdrop {
                MiniBackdrop::None | MiniBackdrop::Mica => Bg::Opaque,
                MiniBackdrop::Acrylic => Bg::Blurred,
            });
            extend_frame_into_client_area(hwnd, cfg.main_backdrop == MiniBackdrop::Mica);
            apply_mini_backdrop(
                hwnd,
                if cfg.main_backdrop == MiniBackdrop::Mica {
                    MiniBackdrop::Mica
                } else {
                    MiniBackdrop::None
                },
            );
            self.applied_frame = Some(frame);
        }
        if self.last_theme != theme {
            self.last_theme = theme;
            self.url_input.update(cx, |i, cx| i.set_theme(theme, cx));
            self.search_input.update(cx, |i, cx| i.set_theme(theme, cx));
            self.custom_speed_input
                .update(cx, |i, cx| i.set_theme(theme, cx));
        }

        if self.show_settings {
            let weak_main = cx.entity().downgrade();
            return self
                .settings_view
                .update(cx, |settings, cx| {
                    settings
                        .render_panel(
                            theme,
                            move |_, app| {
                                let _ = weak_main.update(app, |main, cx| {
                                    main.show_settings = false;
                                    let handle =
                                        main.settings_return_focus.take().unwrap_or_else(|| {
                                            main.url_input.read(cx).focus_handle(cx)
                                        });
                                    main.pending_focus_restore = Some(handle);
                                    cx.notify();
                                });
                            },
                            window,
                            cx,
                        )
                        .into_any_element()
                })
                .into_any_element();
        }

        let add_handle = self.control_handle("add-url-btn", cx);
        let filter_handles: [FocusHandle; FILTER_CHIP_IDS.len()] =
            std::array::from_fn(|ix| self.control_handle(FILTER_CHIP_IDS[ix], cx));
        let retry_handle = self.control_handle("retry-failed", cx);
        let clear_handle = self.control_handle("clear-completed", cx);
        let after_handle = self.control_handle("after-hook-btn", cx);
        let focus_handle = self.control_handle("focus-mode-btn", cx);
        let speed_handle = self.control_handle("speed-pill", cx);
        let mini_handle = self.control_handle("mini-btn", cx);
        let settings_handle = self.control_handle("settings-btn", cx);
        let paste_handle = self.control_handle("empty-paste", cx);
        let clear_filter_handle = self.control_handle("empty-clear", cx);
        // Only build the hidden menu's focus handles when it is actually open.
        let pill_handles: Vec<FocusHandle> = if self.show_speed_menu {
            SPEED_PILLS
                .iter()
                .map(|(id, _, _)| self.control_handle(*id, cx))
                .collect()
        } else {
            Vec::new()
        };
        if self.show_speed_menu
            && !self.speed_menu_was_open
            && let Some(first) = pill_handles.first()
        {
            window.focus(first);
        }
        self.speed_menu_was_open = self.show_speed_menu;

        // Borrow the trimmed query instead of allocating a lowercase copy per render;
        // the case-insensitive matcher folds both sides itself.
        let search_query = self.search_input.read(cx).text().trim();
        let has_failed = self.snapshot.has_error;
        // Map visible positions to row indices instead of cloning every item: the row data
        // stays behind the snapshot `Arc` and only the visible rows are borrowed in the
        // list processor below. The unfiltered case needs no Vec at all (see RowIndexMap).
        let list_indices =
            RowIndexMap::build(&self.snapshot.items, self.status_filter, search_query);
        let has_rows = !list_indices.is_empty();
        // Reuse the theme and config already resolved for this frame instead of rebuilding them
        // inside the list processor on every paint.
        let row_theme = theme;
        let show_segment_progress = cfg.show_segment_progress;
        // P-21: sample the clock once per render frame instead of once per finalizing row.
        let now_unix = unix_now_secs();
        let download_list = uniform_list(
            "download-rows",
            list_indices.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                // Clone the snapshot Arc once per processor invocation and borrow
                // rows from it, instead of one Arc clone per visible row per frame.
                let items = Arc::clone(&this.snapshot.items);
                range
                    .filter_map(|ix| {
                        let row_ix = list_indices.get(ix)?;
                        let item = items.get(row_ix)?;
                        let id = item.id;
                        let hash_state = this.hash_states.get(&id).cloned();
                        let delete_armed = this
                            .armed_delete
                            .is_some_and(|(armed_id, _)| armed_id == id);
                        Some(
                            div()
                                .w_full()
                                .child(this.render_download_row(
                                    item,
                                    RowView {
                                        shown_speed_bps: this.speed_display.row(id),
                                        show_segments: show_segment_progress,
                                        hash_state: hash_state.as_ref(),
                                        delete_armed,
                                        now_unix,
                                    },
                                    row_theme,
                                    window,
                                    cx,
                                ))
                                .into_any_element(),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full();

        // Detection result is cached by the poller; render only applies the cheap filters.
        // The O(N) duplicate-URL scan is cached by `(clipboard fingerprint, ids_revision)` so a
        // visible clipboard candidate no longer walks all rows on every 20 Hz frame (P-10).
        let clipboard_suggestion = match self.clipboard_candidate.clone() {
            Some(candidate) if !self.dismissed_clipboard.contains(&candidate.0) => {
                let key = (self.last_clipboard_fingerprint, self.snapshot.ids_revision);
                let listed = match self.clipboard_listed_cache {
                    Some((cached_key, listed)) if cached_key == key => listed,
                    _ => {
                        let listed = clipboard_url_is_listed(
                            &candidate.0,
                            self.snapshot.items.iter().map(|item| item.url.as_str()),
                        );
                        self.clipboard_listed_cache = Some((key, listed));
                        listed
                    }
                };
                (!listed).then_some(candidate)
            }
            _ => None,
        };
        // Focus handles for the banner/ZIP actions below, created up front so
        // the builder closures only borrow them.
        let dup_open_handle = self.control_handle("dup-open-btn", cx);
        let dup_again_handle = self.control_handle("dup-again-btn", cx);
        let dup_dismiss_handle = self.control_handle("dup-dismiss-btn", cx);
        let power_cancel_handle = self.control_handle("power-cancel-btn", cx);
        let clip_add_handle = self.control_handle("clip-add-btn", cx);
        let clip_dismiss_handle = self.control_handle("clip-dismiss-btn", cx);
        let zip_close_handle = self.control_handle("zip-close-btn", cx);
        let zip_all_handle = self.control_handle("zip-all-btn", cx);
        let zip_none_handle = self.control_handle("zip-none-btn", cx);
        let zip_extract_handle = self.control_handle("zip-extract-btn", cx);

        let max_speed = self
            .speed_history
            .iter()
            .copied()
            .max()
            .unwrap_or(1)
            .max(1024);
        let sparkline_bars: Vec<_> = self
            .speed_history
            .iter()
            .map(|&bps| {
                let h_px = if bps == 0 {
                    2.0
                } else {
                    ((bps as f32 / max_speed as f32) * 14.0).clamp(2.0, 14.0)
                };
                div().w(px(2.0)).h(px(h_px)).rounded_sm().bg(if bps > 0 {
                    theme.accent
                } else {
                    theme.border
                })
            })
            .collect();

        let focus_active = self.snapshot.speed_limit_bps == FOCUS_MODE_BPS;
        let has_completed = self.snapshot.has_completed;
        let clear_completed_label = if self.armed_clear_completed {
            "Confirm clear"
        } else {
            "Clear completed"
        };
        let speed_label = if self.snapshot.speed_limit_bps == 0 {
            "Unlimited".to_string()
        } else if focus_active {
            format!("Focus · {}", format_speed(self.snapshot.speed_limit_bps))
        } else {
            format_speed(self.snapshot.speed_limit_bps)
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.window_bg)
            .text_color(theme.text_primary)
            .key_context("LeanGetMain")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_main_paste))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_close_overlay))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_drop::<ExternalPaths>(cx.listener(Self::on_drop_paths))
            .child(
                // Top intake bar
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_3()
                    .border_b_1()
                    .border_color(theme.hairline)
                    .bg(theme.surface_alt)
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.url_input.clone()))
                            .child(
                                div()
                                    .id("add-url-btn")
                                    .px_3p5()
                                    .h(px(32.0))
                                    .flex()
                                    .items_center()
                                    .rounded(metrics::RADIUS_MD)
                                    .bg(theme.primary_bg)
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.primary_fg)
                                    .border_1()
                                    .border_color(if add_handle.is_focused(window) {
                                        theme.primary_fg
                                    } else {
                                        theme.primary_bg
                                    })
                                    .cursor_pointer()
                                    .track_focus(&add_handle)
                                    .tab_stop(true)
                                    .hover(|s| s.bg(theme.primary_hover))
                                    .active(|s| s.bg(theme.primary_hover))
                                    .on_key_down(cx.listener(
                                        |this, ev: &gpui::KeyDownEvent, _, cx| {
                                            if is_activation_key(ev) {
                                                this.submit_url_bar(cx);
                                            }
                                        },
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.submit_url_bar(cx)))
                                    .child("Download"),
                            ),
                    )
                    .when(!self.snapshot.items.is_empty(), |el| {
                        let seg_active_bg =
                            if theme.is_dark { theme.surface_hover } else { theme.bg };
                        let filter_chips = [
                            ("flt-All", "All", StatusFilter::All),
                            ("flt-Active", "Active", StatusFilter::Active),
                            ("flt-Paused", "Paused", StatusFilter::Paused),
                            ("flt-Done", "Done", StatusFilter::Completed),
                            ("flt-Failed", "Failed", StatusFilter::Failed),
                        ];
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    // Segmented control: one track, the active filter is a raised segment.
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.0))
                                        .p(px(3.0))
                                        .rounded(metrics::RADIUS_LG)
                                        .bg(if theme.is_dark { theme.bg } else { theme.surface_hover })
                                        .children(
                                        filter_chips.into_iter().enumerate().map(
                                            |(ix, (chip_id, label, filter))| {
                                            let active = self.status_filter == filter;
                                            let chip_handle = &filter_handles[ix];
                                            let chip_focused = chip_handle.is_focused(window);
                                            let chip_handle = chip_handle.clone();
                                            div()
                                                .id(SharedString::from(chip_id))
                                                .px_2()
                                                .py_1()
                                                .rounded(metrics::RADIUS_MD)
                                                .text_size(px(13.0))
                                                .cursor_pointer()
                                                .track_focus(&chip_handle)
                                                .tab_stop(true)
                                                .bg(if active {
                                                    seg_active_bg
                                                } else {
                                                    gpui::transparent_black()
                                                })
                                                .text_color(if active {
                                                    theme.text_primary
                                                } else {
                                                    theme.text_muted
                                                })
                                                .when(active, |el| {
                                                    el.font_weight(gpui::FontWeight::SEMIBOLD)
                                                })
                                                .border_1()
                                                .border_color(if chip_focused {
                                                    theme.text_primary
                                                } else {
                                                    gpui::transparent_black()
                                                })
                                                .hover(move |s| {
                                                    s.bg(seg_active_bg).text_color(theme.text_primary)
                                                })
                                                .on_key_down(cx.listener(
                                                    move |this, ev: &gpui::KeyDownEvent, _, cx| {
                                                        if is_activation_key(ev) {
                                                            this.status_filter = filter;
                                                            cx.notify();
                                                        }
                                                    },
                                                ))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.status_filter = filter;
                                                    cx.notify();
                                                }))
                                                .child(label)
                                        }),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .when(has_failed, |el| {
                                                    el.child(
                                                        row_button(
                                                            theme,
                                                            "retry-failed",
                                                            "Retry failed",
                                                        )
                                                        .bg(theme.surface)
                                                        .border_color(if retry_handle.is_focused(window) {
                                                            theme.text_primary
                                                        } else {
                                                            theme.control_border
                                                        })
                                                        .text_color(theme.warning)
                                                        .track_focus(&retry_handle)
                                                        .tab_stop(true)
                                                        .on_key_down(cx.listener(
                                                            |this, ev: &gpui::KeyDownEvent, _, _| {
                                                                if is_activation_key(ev) {
                                                                    this.shared.engine.retry_failed();
                                                                }
                                                            },
                                                        ))
                                                        .on_click(cx.listener(|this, _, _, _| {
                                                            this.shared.engine.retry_failed();
                                                        })),
                                                    )
                                                })
                                                .when(has_completed, |el| {
                                                    el.child(
                                                        row_button(
                                                            theme,
                                                            "clear-completed",
                                                            clear_completed_label,
                                                        )
                                                        .bg(theme.surface)
                                                        .border_color(if clear_handle.is_focused(window) {
                                                            theme.text_primary
                                                        } else {
                                                            theme.control_border
                                                        })
                                                        .track_focus(&clear_handle)
                                                        .tab_stop(true)
                                                        .on_key_down(cx.listener(
                                                            |this, ev: &gpui::KeyDownEvent, _, cx| {
                                                                if is_activation_key(ev) {
                                                                    this.on_clear_completed_click(cx);
                                                                }
                                                            },
                                                        ))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.on_clear_completed_click(cx);
                                                        })),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div().w(px(180.0)).child(self.search_input.clone()),
                                        ),
                                )
                        )
                    })
                    .when_some(self.status_error.as_ref(), |el, err| {
                        el.child(div().text_size(px(13.0)).text_color(theme.danger).child(err.clone()))
                    })
                    .when_some(self.shared.active_browser_intake(), |el, name| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.accent)
                                .text_size(px(13.0))
                                .text_color(theme.accent_text)
                                .child(format!("↓ Caught from browser · {name}")),
                        )
                    })
                    .when_some(self.duplicate_prompt.clone(), |el, (existing, pending_url)| {
                        let open_existing = existing.target_path.clone();
                        let open_existing_key = open_existing.clone();
                        let pending_url_key = pending_url.clone();
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.warning)
                                .text_size(px(13.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .line_clamp(1).text_ellipsis()
                                        .text_color(theme.warning)
                                        .id("dup-filename").tooltip(text_tooltip(theme, existing.filename.clone()))
                                        .child(format!("Already downloaded: {}", existing.filename)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            focus_button(
                                                row_button(theme, "dup-open", "Open existing")
                                                    .text_color(theme.accent_text)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.pending_focus_restore =
                                                            Some(this.url_input.read(cx).focus_handle(cx));
                                                        shell::open_file(
                                                            open_existing.clone(),
                                                        );
                                                        this.duplicate_prompt = None;
                                                        cx.notify();
                                                    })),
                                                &dup_open_handle,
                                                dup_open_handle.is_focused(window),
                                                theme,
                                                cx,
                                                move |this, cx| {
                                                    this.pending_focus_restore =
                                                        Some(this.url_input.read(cx).focus_handle(cx));
                                                    shell::open_file(open_existing_key.clone());
                                                    this.duplicate_prompt = None;
                                                    cx.notify();
                                                },
                                            ),
                                        )
                                        .child(
                                            focus_button(
                                                row_button(theme, "dup-again", "Download again").on_click(
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.pending_focus_restore =
                                                            Some(this.url_input.read(cx).focus_handle(cx));
                                                        this.add_urls_forced_async(
                                                            &pending_url,
                                                            cx,
                                                        );
                                                    }),
                                                ),
                                                &dup_again_handle,
                                                dup_again_handle.is_focused(window),
                                                theme,
                                                cx,
                                                move |this, cx| {
                                                    this.pending_focus_restore =
                                                        Some(this.url_input.read(cx).focus_handle(cx));
                                                    this.add_urls_forced_async(
                                                        &pending_url_key,
                                                        cx,
                                                    );
                                                },
                                            ),
                                        )
                                        .child(
                                            focus_button(
                                                row_icon_button(
                                                    theme,
                                                    "dup-dismiss",
                                                    "icons/close.svg",
                                                    theme.text_primary,
                                                )
                                                .tooltip(text_tooltip(theme, "Dismiss"))
                                                .on_click(
                                                    cx.listener(|this, _, _, cx| {
                                                        this.pending_focus_restore =
                                                            Some(this.url_input.read(cx).focus_handle(cx));
                                                        this.duplicate_prompt = None;
                                                        cx.notify();
                                                    }),
                                                ),
                                                &dup_dismiss_handle,
                                                dup_dismiss_handle.is_focused(window),
                                                theme,
                                                cx,
                                                |this, cx| {
                                                    this.pending_focus_restore =
                                                        Some(this.url_input.read(cx).focus_handle(cx));
                                                    this.duplicate_prompt = None;
                                                    cx.notify();
                                                },
                                            ),
                                        ),
                                ),
                        )
                    })
                    .when_some(self.power_countdown, |el, (act, secs)| {
                        let label = match act {
                            AfterCompletionAction::Sleep => format!("Queue finished · Sleeping PC in {secs}s"),
                            AfterCompletionAction::Shutdown => {
                                format!("Queue finished · Shutting down PC in {secs}s")
                            }
                            _ => format!("Action in {secs}s"),
                        };
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.danger)
                                .text_size(px(13.0))
                                .child(div().text_color(theme.danger).child(label))
                                .child(focus_button(
                                    row_button(theme, "cancel-power-countdown", "Cancel")
                                        .text_color(theme.danger)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_focus_restore =
                                                Some(this.url_input.read(cx).focus_handle(cx));
                                            this.shared.cancel_power_countdown();
                                            this.shared.set_after_completion_action(
                                                AfterCompletionAction::None,
                                            );
                                            this.power_countdown = None;
                                            cx.notify();
                                        })),
                                    &power_cancel_handle,
                                    power_cancel_handle.is_focused(window),
                                    theme,
                                    cx,
                                    |this, cx| {
                                        this.pending_focus_restore =
                                            Some(this.url_input.read(cx).focus_handle(cx));
                                        this.shared.cancel_power_countdown();
                                        this.shared.set_after_completion_action(
                                            AfterCompletionAction::None,
                                        );
                                        this.power_countdown = None;
                                        cx.notify();
                                    },
                                )),
                        )
                    })
                    .when_some(clipboard_suggestion, |el, (clip_url, clip_name)| {
                        let url_add = clip_url.clone();
                        let url_add_key = url_add.clone();
                        let url_dismiss = clip_url.clone();
                        let url_dismiss_key = url_dismiss.clone();
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.hairline)
                                .text_size(px(13.0))
                                .child(focus_button(
                                    div()
                                        .id("clip-sniffer-add")
                                        .flex_1()
                                        .min_w_0()
                                        .line_clamp(1).text_ellipsis()
                                        .text_color(theme.accent_text)
                                        .cursor_pointer()
                                        .tooltip(text_tooltip(theme, clip_url.clone()))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pending_focus_restore =
                                                Some(this.url_input.read(cx).focus_handle(cx));
                                            this.add_urls_from_text_async(&url_add, false, cx);
                                            this.dismiss_clipboard_url(url_add.clone(), cx);
                                        }))
                                        .child(format!("↓ Download {clip_name}")),
                                    &clip_add_handle,
                                    clip_add_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |this, cx| {
                                        this.pending_focus_restore =
                                            Some(this.url_input.read(cx).focus_handle(cx));
                                        this.add_urls_from_text_async(&url_add_key, false, cx);
                                        this.dismiss_clipboard_url(url_add_key.clone(), cx);
                                    },
                                ))
                                .child(focus_button(
                                    div()
                                        .id("clip-sniffer-dismiss")
                                        .w(px(24.0))
                                        .h(px(24.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(metrics::RADIUS_MD)
                                        .border_1()
                                        .border_color(gpui::transparent_black())
                                        .text_color(theme.text_muted)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.surface_hover))
                                        .tooltip(text_tooltip(theme, "Dismiss"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pending_focus_restore =
                                                Some(this.url_input.read(cx).focus_handle(cx));
                                            this.dismiss_clipboard_url(url_dismiss.clone(), cx);
                                        }))
                                        .child("×"),
                                    &clip_dismiss_handle,
                                    clip_dismiss_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |this, cx| {
                                        this.pending_focus_restore =
                                            Some(this.url_input.read(cx).focus_handle(cx));
                                        this.dismiss_clipboard_url(url_dismiss_key.clone(), cx);
                                    },
                                )),
                        )
                    }),
            )
            .child(
                // Scrollable download list
                div()
                    .id("download-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .when(!has_rows, |el| {
                        let list_empty = self.snapshot.items.is_empty();
                        let empty_msg = if list_empty {
                            "Paste a URL (Ctrl+V), drop a link, or start a download in Chrome."
                        } else {
                            "No downloads match the current filter."
                        };
                        let (action_label, action_id) = if list_empty {
                            ("Paste from clipboard", "empty-paste")
                        } else {
                            ("Clear filters", "empty-clear")
                        };
                        el.justify_center()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_3()
                                    .px_6()
                                    .py_5()
                                    .rounded_lg()
                                    .bg(theme.surface)
                                    .border_1()
                                    .border_color(theme.hairline)
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(theme.text_muted)
                                            .child(empty_msg),
                                    )
                                    .child({
                                        let empty_handle = if list_empty {
                                            paste_handle.clone()
                                        } else {
                                            clear_filter_handle.clone()
                                        };
                                        row_button(theme, action_id, action_label)
                                            .when(empty_handle.is_focused(window), |el| {
                                                el.border_color(theme.text_primary)
                                            })
                                            .track_focus(&empty_handle)
                                            .tab_stop(true)
                                            .on_key_down(cx.listener(
                                                |this, ev: &gpui::KeyDownEvent, _, cx| {
                                                    if is_activation_key(ev) {
                                                        this.run_empty_action(cx);
                                                    }
                                                },
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.run_empty_action(cx);
                                            }))
                                    }),
                            )
                    })
                    .when(has_rows, |el| el.child(download_list)),
            )
            .when(self.show_speed_menu, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .bg(theme.surface_alt)
                        .border_t_1()
                        .border_color(theme.hairline)
                        .child(
                            row_button(theme, "focus-mode-btn", "Focus mode")
                                .when(focus_active, |el| {
                                    el.bg(theme.selection_bg)
                                        .border_color(theme.accent)
                                        .text_color(theme.accent_text)
                                })
                                .when(focus_handle.is_focused(window), |el| {
                                    el.border_color(theme.text_primary)
                                })
                                .track_focus(&focus_handle)
                                .tab_stop(true)
                                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                                    if is_activation_key(ev) {
                                        this.toggle_focus_mode(cx);
                                    }
                                }))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_focus_mode(cx)))
                                .tooltip(text_tooltip(
                                    theme,
                                    "Cap speed at 2 MB/s while you work. Click again to restore your previous limit",
                                )),
                        )
                        .children(SPEED_PILLS.into_iter().enumerate().map(
                            |(ix, (pill_id, label, bps))| {
                            let pill_handle = pill_handles[ix].clone();
                            let pill_focused = pill_handle.is_focused(window);
                            row_button(theme, SharedString::from(pill_id), label)
                                .when(pill_focused, |el| el.border_color(theme.text_primary))
                                .track_focus(&pill_handle)
                                .tab_stop(true)
                                .on_key_down(cx.listener(
                                    move |this, ev: &gpui::KeyDownEvent, _, cx| {
                                        if is_activation_key(ev) {
                                            this.apply_speed_limit(bps, cx);
                                        }
                                    },
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.apply_speed_limit(bps, cx);
                                }))
                        }))
                        .child(div().w(px(120.0)).child(self.custom_speed_input.clone()))
                        .when_some(self.speed_input_error.as_ref(), |el, err| {
                            el.child(div().text_size(px(13.0)).text_color(theme.danger).child(err.clone()))
                        }),
                )
            })
            .child(
                // Bottom status bar
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.hairline)
                    .bg(theme.surface_alt)
                    .text_size(px(13.0))
                    .child(tnum(
                        div()
                            .flex()
                            .items_center()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_2()
                            .text_color(theme.text_muted)
                            .child(format!(
                                "{} active · {}",
                                self.snapshot.active_count,
                                format_speed(self.speed_display.total())
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_end()
                                    .h(px(14.0))
                                    .gap(px(1.0))
                                    .children(sparkline_bars),
                            ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .child({
                                let after = self.shared.after_completion_action();
                                let after_label = match after {
                                    AfterCompletionAction::None => "After: Off",
                                    AfterCompletionAction::OpenFolder => "After: Folder",
                                    AfterCompletionAction::Sleep => "After: Sleep",
                                    AfterCompletionAction::Shutdown => "After: Shutdown",
                                };
                                status_button(theme, "after-hook-btn", "icons/power.svg", after_label)
                                    .when(after != AfterCompletionAction::None, |el| {
                                        el.text_color(theme.accent_text).border_color(theme.accent)
                                    })
                                    .when(after_handle.is_focused(window), |el| {
                                        el.border_color(theme.text_primary)
                                    })
                                    .track_focus(&after_handle)
                                    .tab_stop(true)
                                    .on_key_down(cx.listener(
                                        |this, ev: &gpui::KeyDownEvent, _, cx| {
                                            if is_activation_key(ev) {
                                                this.toggle_after_hook(cx);
                                            }
                                        },
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_after_hook(cx)))
                                    .tooltip(text_tooltip(
                                        theme,
                                        "When the queue finishes. Click to cycle: Off, open folder, sleep, shut down",
                                    ))
                            })
                            .child(
                                tnum(
                                    status_button(theme, "speed-pill", "icons/gauge.svg", SharedString::from(speed_label))
                                        .tooltip(text_tooltip(theme, "Speed limit"))
                                        .when(speed_handle.is_focused(window), |el| {
                                            el.border_color(theme.text_primary)
                                        })
                                        .track_focus(&speed_handle)
                                        .tab_stop(true)
                                        .on_key_down(cx.listener(
                                            |this, ev: &gpui::KeyDownEvent, _, cx| {
                                                if is_activation_key(ev) {
                                                    this.toggle_speed_menu(cx);
                                                }
                                            },
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_speed_menu(cx);
                                        })),
                                ),
                            )
                            .child(
                                status_button(theme, "mini-btn", "icons/pip.svg", "Mini View")
                                    .when(mini_handle.is_focused(window), |el| {
                                        el.border_color(theme.text_primary)
                                    })
                                    .track_focus(&mini_handle)
                                    .tab_stop(true)
                                    .on_key_down(cx.listener(
                                        |this, ev: &gpui::KeyDownEvent, _, _| {
                                            if is_activation_key(ev) {
                                                this.shared.request_mode(AppMode::Mini);
                                            }
                                        },
                                    ))
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.shared.request_mode(AppMode::Mini);
                                    })),
                            )
                            .child(
                                status_button(theme, "settings-btn", "icons/sliders.svg", "Settings")
                                    .when(settings_handle.is_focused(window), |el| {
                                        el.border_color(theme.text_primary)
                                    })
                                    .track_focus(&settings_handle)
                                    .tab_stop(true)
                                    .on_key_down(cx.listener(
                                        |this, ev: &gpui::KeyDownEvent, window, cx| {
                                            if is_activation_key(ev) {
                                                this.open_settings(window, cx);
                                            }
                                        },
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(window, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(
                self.context_menu.as_ref().and_then(|menu| {
                    self.snapshot
                        .items
                        .iter()
                        .find(|i| i.id == menu.id)
                        .map(|item| (menu.clone(), item.clone()))
                }),
                |el, (menu, item)| {
                    let vp = window.viewport_size();
                    let menu_w = px(196.0);
                    let menu_h = px(252.0);
                    let max_x = (vp.width - menu_w - px(8.0)).max(px(8.0));
                    let max_y = (vp.height - menu_h - px(8.0)).max(px(8.0));
                    let left = menu.position.x.max(px(8.0)).min(max_x);
                    let top = menu.position.y.max(px(8.0)).min(max_y);
                    let id = item.id;
                    let is_completed = item.status.is_terminal();
                    let is_running = item.status.is_active();
                    let is_queued = matches!(item.status, DownloadStatus::Queued);
                    let is_finalizing = matches!(item.status, DownloadStatus::Finalizing);
                    // No upfront path/url clones: the menu re-renders every frame while
                    // open, and the click closures below capture `Arc` clones of the
                    // already-shared row (`item`) and clone the field only at click time.
                    let has_computed_hash = matches!(
                        self.hash_states.get(&id),
                        Some(HashVerifyState::Computed(_))
                    );

                    el.child(
                        div()
                            .id("row-context-backdrop")
                            .absolute()
                            .inset_0()
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.context_menu = None;
                                    cx.notify();
                                }),
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(|this, _, _, cx| {
                                    this.context_menu = None;
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .id("row-context-menu")
                                    .absolute()
                                    .left(left)
                                    .top(top)
                                    .w(menu_w)
                                    .p_1()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .rounded_md()
                                    .bg(theme.surface_alt)
                                    .border_1()
                                    .border_color(theme.hairline)
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        |_, _, cx| cx.stop_propagation(),
                                    )
                                    .when(is_completed, |m| {
                                        let open_row = Arc::clone(&item);
                                        let rev_row = Arc::clone(&item);
                                        let sha_row = Arc::clone(&item);
                                        m.child(context_menu_item(
                                            theme,
                                            "ctx-open",
                                            "Open file",
                                            theme.text_primary,
                                            ctx_handle(&menu, "ctx-open"),
                                            ctx_focused(&menu, "ctx-open", window),
                                            cx,
                                            move |this, _, cx| {
                                                shell::open_file(open_row.target_path.clone());
                                                this.context_menu = None;
                                                cx.notify();
                                            },
                                        ))
                                        .child(context_menu_item(
                                            theme,
                                            "ctx-reveal",
                                            "Reveal in Explorer",
                                            theme.text_primary,
                                            ctx_handle(&menu, "ctx-reveal"),
                                            ctx_focused(&menu, "ctx-reveal", window),
                                            cx,
                                            move |this, _, cx| {
                                                shell::reveal(rev_row.target_path.clone());
                                                this.context_menu = None;
                                                cx.notify();
                                            },
                                        ))
                                        .when(has_computed_hash, |m| {
                                            m.child(context_menu_item(
                                                theme,
                                                "ctx-copy-hash",
                                                "Copy SHA-256",
                                                theme.accent_text,
                                                ctx_handle(&menu, "ctx-copy-hash"),
                                                ctx_focused(&menu, "ctx-copy-hash", window),
                                                cx,
                                                move |this, _, cx| {
                                                    this.copy_hash(id, cx);
                                                    this.context_menu = None;
                                                    cx.notify();
                                                },
                                            ))
                                        })
                                        .when(!has_computed_hash, |m| {
                                            m.child(context_menu_item(
                                                theme,
                                                "ctx-sha",
                                                "Verify SHA-256",
                                                theme.text_primary,
                                                ctx_handle(&menu, "ctx-sha"),
                                                ctx_focused(&menu, "ctx-sha", window),
                                                cx,
                                                move |this, _, cx| {
                                                    this.verify_sha256(id, sha_row.target_path.clone(), cx);
                                                    this.context_menu = None;
                                                    cx.notify();
                                                },
                                            ))
                                        })
                                    })
                                    .when(!is_completed && !is_finalizing, |m| {
                                        let toggle = toggle_action(is_running, is_queued);
                                        m.child(context_menu_item(
                                            theme,
                                            "ctx-toggle",
                                            match toggle {
                                                ToggleAction::Pause => "Pause",
                                                ToggleAction::Resume => "Resume",
                                            },
                                            theme.text_primary,
                                            ctx_handle(&menu, "ctx-toggle"),
                                            ctx_focused(&menu, "ctx-toggle", window),
                                            cx,
                                            move |this, _, cx| {
                                                match toggle {
                                                    ToggleAction::Pause => {
                                                        this.shared.engine.pause(id)
                                                    }
                                                    ToggleAction::Resume => {
                                                        this.shared.engine.resume(id)
                                                    }
                                                }
                                                this.context_menu = None;
                                                cx.notify();
                                            },
                                        ))
                                        .when(is_queued, |m| {
                                            m.child(context_menu_item(
                                                theme,
                                                "ctx-start-now",
                                                "Start now",
                                                theme.text_primary,
                                                ctx_handle(&menu, "ctx-start-now"),
                                                ctx_focused(&menu, "ctx-start-now", window),
                                                cx,
                                                move |this, _, cx| {
                                                    this.shared.engine.start_now(id);
                                                    this.context_menu = None;
                                                    cx.notify();
                                                },
                                            ))
                                        })
                                        // Like the row buttons: only a stopped download can be relinked.
                                        .when(!is_running && !is_queued, |m| {
                                            m.child(context_menu_item(
                                                theme,
                                                "ctx-update-url",
                                                "Update URL",
                                                theme.text_primary,
                                                ctx_handle(&menu, "ctx-update-url"),
                                                ctx_focused(&menu, "ctx-update-url", window),
                                                cx,
                                                move |this, _, cx| {
                                                    this.update_row_url(id, cx);
                                                    this.context_menu = None;
                                                    cx.notify();
                                                },
                                            ))
                                        })
                                    })
                                    .when(is_finalizing, |m| {
                                        m.child(context_menu_item(
                                            theme,
                                            "ctx-cancel-post",
                                            "Cancel post-processing",
                                            theme.text_primary,
                                            ctx_handle(&menu, "ctx-cancel-post"),
                                            ctx_focused(&menu, "ctx-cancel-post", window),
                                            cx,
                                            move |this, _, cx| {
                                                this.shared.engine.cancel_post_processing(id);
                                                this.context_menu = None;
                                                cx.notify();
                                            },
                                        ))
                                    })
                                    .when(!is_completed, |m| {
                                        // The partial file exists while the download runs; if it
                                        // does not, the async reveal falls back to the parent folder.
                                        let rev_row = Arc::clone(&item);
                                        m.child(context_menu_item(
                                            theme,
                                            "ctx-reveal-part",
                                            "Reveal in Explorer",
                                            theme.text_primary,
                                            ctx_handle(&menu, "ctx-reveal-part"),
                                            ctx_focused(&menu, "ctx-reveal-part", window),
                                            cx,
                                            move |this, _, cx| {
                                                shell::reveal(rev_row.part_path.clone());
                                                this.context_menu = None;
                                                cx.notify();
                                            },
                                        ))
                                    })
                                    .when(looks_like_zip_url(&item.url), |m| {
                                        let zip_item = Arc::clone(&item);
                                        m.child(context_menu_item(
                                            theme,
                                            "ctx-inspect-zip",
                                            "Inspect ZIP…",
                                            theme.accent_text,
                                            ctx_handle(&menu, "ctx-inspect-zip"),
                                            ctx_focused(&menu, "ctx-inspect-zip", window),
                                            cx,
                                            move |this, window, cx| {
                                                this.open_zip_preview(zip_item.clone(), window, cx);
                                            },
                                        ))
                                    })
                                    .child(context_menu_item(
                                        theme,
                                        "ctx-copy-url",
                                        "Copy URL",
                                        theme.text_primary,
                                        ctx_handle(&menu, "ctx-copy-url"),
                                        ctx_focused(&menu, "ctx-copy-url", window),
                                        cx,
                                        move |this, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                item.url.clone(),
                                            ));
                                            this.context_menu = None;
                                            cx.notify();
                                        },
                                    ))
                                    .when(!is_finalizing, |m| {
                                        m.child(div().h(px(1.0)).my_0p5().bg(theme.border))
                                            .child(context_menu_item(
                                                theme,
                                                "ctx-remove",
                                                if is_completed {
                                                    "Remove"
                                                } else {
                                                    "Cancel & delete partial"
                                                },
                                                theme.danger,
                                                ctx_handle(&menu, "ctx-remove"),
                                                ctx_focused(&menu, "ctx-remove", window),
                                                cx,
                                                move |this, _, cx| {
                                                    this.shared.engine.cancel_remove(id, false);
                                                    this.context_menu = None;
                                                    cx.notify();
                                                },
                                            ))
                                    }),
                            ),
                    )
                },
            )
            .when_some(self.zip_preview.current(), |el, state| {
                let entry_count = state.entries.len();
                let loading = state.loading;
                let extracting = state.extracting;
                let is_error = state.error.is_some();
                // One owned copy each, borrowed from the preview state: the
                // old String clones added a second copy when converting to
                // SharedString, and the tooltip clones below are refcounts.
                // Error still wins over result, with identical content.
                let status_line = state
                    .error
                    .as_deref()
                    .or(state.result.as_deref())
                    .map(SharedString::new);
                let display_name = SharedString::new(state.display_name.as_str());
                // Only the count is read here; the row processor below
                // re-borrows `selected` via `current()`, so no clone is
                // borrow-load-bearing (R18).
                let selected_count = state.selected.len();
                let viewport = window.viewport_size();
                let card_w = px(660.0).min((viewport.width - px(48.0)).max(px(320.0)));
                let card_h = px(520.0).min((viewport.height - px(48.0)).max(px(240.0)));

                let scroll = state.scroll.clone();
                let zip_rows = uniform_list(
                    "zip-preview-rows",
                    entry_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                        let Some(state) = this.zip_preview.current() else {
                            return Vec::new();
                        };
                        let mut zip_row_elements = Vec::new();
                        // Clone the visible range up front: `state` borrows `this`,
                        // and `control_handle` below needs `&mut this`.
                        let range_entries: Vec<(
                            usize,
                            crate::core::remote_zip::RemoteZipEntry,
                            bool,
                        )> = range
                            .filter_map(|index| {
                                let entry = state.entries.get(index)?;
                                Some((index, entry.clone(), state.selected.contains(&index)))
                            })
                            .collect();
                        for (index, entry, checked) in range_entries {
                            let selectable = entry.is_selectable();
                            let name = entry.name.clone();
                            let size = format_bytes(entry.uncompressed_size);
                                let handle = this.control_handle(format!("zip-entry-{index}"), cx);
                                let focused = handle.is_focused(window);
                            zip_row_elements.push(
                                div()
                                        .id(("zip-row", index))
                                        .h(px(28.0))
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .px_2()
                                        .rounded(metrics::RADIUS_MD)
                                        .when(selectable, |d| {
                                            d.cursor_pointer().hover(|s| s.bg(theme.surface_hover))
                                        })
                                        .when(!selectable, |d| d.opacity(0.4))
                                        .when(checked, |d| d.bg(theme.surface))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_zip_entry(index, cx);
                                        }))
                                        .when(selectable, |d| {
                                            d.border_1()
                                                .track_focus(&handle)
                                                .tab_stop(true)
                                                .when(focused, |d| {
                                                    d.border_color(theme.text_primary)
                                                })
                                                .on_key_down(cx.listener(
                                                    move |this, ev: &gpui::KeyDownEvent, _, cx| {
                                                        if is_activation_key(ev) {
                                                            this.toggle_zip_entry(index, cx);
                                                        }
                                                    },
                                                ))
                                        })
                                        .child(
                                            div()
                                                .w(px(14.0))
                                                .text_size(px(12.0))
                                                .text_color(if checked {
                                                    theme.accent_text
                                                } else {
                                                    theme.text_muted
                                                })
                                                .child(if checked { "✓" } else { "·" }),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(12.0))
                                                .line_clamp(1)
                                                .text_ellipsis()
                                                .id(("zip-entry-name", index)).tooltip(text_tooltip(theme, name.clone()))
                                                .child(name),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_size(metrics::TEXT_CAPTION)
                                                .text_color(theme.text_muted)
                                                .child(size),
                                        )
                                        .into_any_element(),
                            );
                        }
                        zip_row_elements
                    }),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(scroll);

                el.child(
                    div()
                        .id("zip-backdrop")
                        .absolute()
                        .inset_0()
                        .bg(theme.bg.opacity(0.9))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.close_zip_preview(cx)),
                        )
                        .child(
                            div()
                                .id("zip-card")
                                .w(card_w)
                                .h(card_h)
                                .flex()
                                .flex_col()
                                .rounded_md()
                                .bg(theme.surface_alt)
                                .border_1()
                                .border_color(theme.hairline)
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation()
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .px_3()
                                        .py_2()
                                        .border_b_1()
                                        .border_color(theme.hairline)
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(px(14.0))
                                                        .line_clamp(1)
                                                        .text_ellipsis()
                                                        .id("zip-name").tooltip(text_tooltip(
                                                            theme,
                                                            display_name.clone(),
                                                        ))
                                                        .child(display_name),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(metrics::TEXT_CAPTION)
                                                        .text_color(theme.text_muted)
                                                        .child(format!(
                                                            "{entry_count} entries · remote ZIP preview"
                                                        )),
                                                ),
                                        )
                                        .child(focus_button(
                                            row_button(theme, "zip-close", "Close").on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.close_zip_preview(cx);
                                                }),
                                            ),
                                            &zip_close_handle,
                                            zip_close_handle.is_focused(window),
                                            theme,
                                            cx,
                                            |this, cx| this.close_zip_preview(cx),
                                        )),
                                )
                                .child(if entry_count == 0 {
                                    div()
                                        .flex_1()
                                        .min_h_0()
                                        .p_4()
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .child(if loading {
                                            "Inspecting archive…"
                                        } else if is_error {
                                            "Archive inspection failed."
                                        } else {
                                            "No extractable entries."
                                        })
                                        .into_any_element()
                                } else {
                                    zip_rows.into_any_element()
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .px_3()
                                        .py_2()
                                        .border_t_1()
                                        .border_color(theme.hairline)
                                        .child(focus_button(
                                            row_button(theme, "zip-select-all", "Select all")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.select_all_zip_entries(cx);
                                                })),
                                            &zip_all_handle,
                                            zip_all_handle.is_focused(window),
                                            theme,
                                            cx,
                                            |this, cx| this.select_all_zip_entries(cx),
                                        ))
                                        .child(focus_button(
                                            row_button(theme, "zip-select-none", "None").on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.select_no_zip_entries(cx);
                                                }),
                                            ),
                                            &zip_none_handle,
                                            zip_none_handle.is_focused(window),
                                            theme,
                                            cx,
                                            |this, cx| this.select_no_zip_entries(cx),
                                        ))
                                        .child(div().flex_1())
                                        .when_some(status_line, |d, line| {
                                            d.child(
                                                div()
                                                    .max_w(px(260.0))
                                                    .text_size(metrics::TEXT_CAPTION)
                                                    .text_color(if is_error {
                                                        theme.danger
                                                    } else {
                                                        theme.text_muted
                                                    })
                                                    .line_clamp(1)
                                                    .text_ellipsis()
                                                    .id("zip-status-line").tooltip(text_tooltip(theme, line.clone()))
                                                    .child(line),
                                            )
                                        })
                                        .child(focus_button(
                                            row_button(
                                                theme,
                                                "zip-extract",
                                                if extracting {
                                                    "Extracting…".to_string()
                                                } else {
                                                    format!("Extract {selected_count}")
                                                },
                                            )
                                            .when(!extracting, |el| {
                                                el.bg(theme.accent)
                                                    .text_color(theme.on_accent)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.extract_selected_zip_entries(cx);
                                            })),
                                            &zip_extract_handle,
                                            zip_extract_handle.is_focused(window),
                                            theme,
                                            cx,
                                            |this, cx| this.extract_selected_zip_entries(cx),
                                        )),
                                ),
                        ),
                )
            })
            .into_any_element()
    }
}

/// Focus handle for a context-menu item, built when the menu opened.
/// Returns `None` if the item was not built for this menu state; rendering
/// then skips focus tracking for that item instead of panicking (LG-004).
fn ctx_handle<'a>(menu: &'a RowContextMenu, id: &'static str) -> Option<&'a FocusHandle> {
    menu.handles.get(id)
}

fn ctx_focused(menu: &RowContextMenu, id: &'static str, window: &Window) -> bool {
    menu.handles.get(id).is_some_and(|h| h.is_focused(window))
}

/// One activation action shared by click and keyboard (Enter/Space).
type ContextMenuActivate = dyn Fn(&mut MainView, &mut Window, &mut Context<MainView>);

#[allow(clippy::too_many_arguments)] // theme+label+color+focus+action; 12 call sites share this shape
fn context_menu_item(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    text_color: gpui::Hsla,
    handle: Option<&FocusHandle>,
    focused: bool,
    cx: &Context<MainView>,
    on_activate: impl Fn(&mut MainView, &mut Window, &mut Context<MainView>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let activate: std::rc::Rc<ContextMenuActivate> = std::rc::Rc::new(on_activate);
    let click_activate = activate.clone();
    div()
        .id(id)
        .w_full()
        .px_2()
        .py_1p5()
        .rounded(metrics::RADIUS_MD)
        .border_1()
        .border_color(gpui::transparent_black())
        .text_xs()
        .text_color(text_color)
        .cursor_pointer()
        .when_some(handle, |el, h| el.track_focus(h).tab_stop(true))
        .when(focused, |el| el.border_color(theme.text_primary))
        .hover(move |s| s.bg(theme.surface_hover))
        .on_click(cx.listener(move |this, _, window, cx| {
            click_activate(this, window, cx);
        }))
        .on_key_down(
            cx.listener(move |this, ev: &gpui::KeyDownEvent, window, cx| {
                if is_activation_key(ev) {
                    activate(this, window, cx);
                }
            }),
        )
        .child(label.into())
}

/// Ghost button with a leading icon for the status bar; the transparent border carries the
/// keyboard focus ring.
fn status_button(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    path: &'static str,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1p5()
        .h(px(28.0))
        .px_2p5()
        .rounded(metrics::RADIUS_MD)
        .border_1()
        .border_color(gpui::transparent_black())
        .text_size(metrics::TEXT_CAPTION)
        .text_color(theme.text_muted)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover).text_color(theme.text_primary))
        .active(|s| s.bg(theme.surface_hover))
        .child(icon(path, theme.text_muted))
        .child(label.into())
}

fn row_button(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded(metrics::RADIUS_MD)
        // Ghost style: no resting fill or edge; the transparent border carries the focus ring.
        .border_1()
        .border_color(gpui::transparent_black())
        .text_size(px(13.0))
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .active(|s| s.bg(theme.surface_hover))
        .child(label.into())
}

/// Icon-only variant of [`row_button`] for destructive/dismiss controls.
fn row_icon_button(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    path: &'static str,
    color: gpui::Hsla,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded(metrics::RADIUS_MD)
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .active(|s| s.bg(theme.surface_hover))
        .child(icon(path, color))
}

/// Adds a stable focus handle, a visible ring and Enter/Space activation to a row button.
fn focus_button(
    el: gpui::Stateful<gpui::Div>,
    handle: &FocusHandle,
    focused: bool,
    theme: ThemeTokens,
    cx: &Context<MainView>,
    activate: impl Fn(&mut MainView, &mut Context<MainView>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    el.track_focus(handle)
        .tab_stop(true)
        .when(focused, |el| el.border_color(theme.text_primary))
        .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, _, cx| {
            if is_activation_key(ev) {
                activate(this, cx);
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::remote_zip::RemoteZipEntry;
    use crate::ui::{format_eta, parse_internet_shortcut, parse_internet_shortcut_text};
    use reqwest::header::HeaderMap;
    use std::fs;

    const HASH_A: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const HASH_B: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn map_item(id: u64, status: DownloadStatus, filename: &str) -> Arc<DownloadItem> {
        Arc::new(DownloadItem {
            id: DownloadId(id),
            url: "https://example.com/x".to_string(),
            filename: filename.to_string(),
            target_path: PathBuf::from("x"),
            part_path: PathBuf::from("x.part"),
            meta_path: PathBuf::from("x.meta"),
            status,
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
            created_at_unix: 0,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
        })
    }

    fn map_items() -> VecDeque<Arc<DownloadItem>> {
        VecDeque::from([
            map_item(1, DownloadStatus::Paused, "a.mkv"),
            map_item(2, DownloadStatus::Downloading, "b.zip"),
            map_item(3, DownloadStatus::Completed, "c.mkv"),
        ])
    }

    #[test]
    fn row_index_map_identity_fast_path_needs_no_vec() {
        let items = map_items();
        let map = RowIndexMap::build(&items, StatusFilter::All, "");
        assert_eq!(map, RowIndexMap::Identity(3));
        assert_eq!(map.len(), 3);
        assert!(!map.is_empty());
        assert_eq!(map.get(0), Some(0));
        assert_eq!(map.get(2), Some(2));
        assert_eq!(map.get(3), None, "past-the-end positions stay unmapped");
    }

    #[test]
    fn row_index_map_filtered_path_keeps_the_old_predicate() {
        let items = map_items();
        assert_eq!(
            RowIndexMap::build(&items, StatusFilter::Completed, ""),
            RowIndexMap::Filtered(vec![2])
        );
        assert_eq!(
            RowIndexMap::build(&items, StatusFilter::All, "mkv"),
            RowIndexMap::Filtered(vec![0, 2])
        );
        assert_eq!(
            RowIndexMap::build(&items, StatusFilter::All, "MkV"),
            RowIndexMap::Filtered(vec![0, 2]),
            "the search query is borrowed raw, not pre-lowercased"
        );
        assert_eq!(
            RowIndexMap::build(&items, StatusFilter::Active, ""),
            RowIndexMap::Filtered(vec![1])
        );
        let none = RowIndexMap::build(&items, StatusFilter::Active, "mkv");
        assert_eq!(none, RowIndexMap::Filtered(Vec::new()));
        assert!(none.is_empty());
        assert_eq!(none.get(0), None);
        let filtered = RowIndexMap::build(&items, StatusFilter::All, "mkv");
        assert_eq!(filtered.get(1), Some(2));
        assert_eq!(filtered.get(2), None);
        assert_eq!(
            RowIndexMap::build(&VecDeque::new(), StatusFilter::All, ""),
            RowIndexMap::Identity(0)
        );
    }

    #[test]
    fn row_control_keys_recover_only_row_download_ids() {
        assert_eq!(row_control_id("open-42"), Some(DownloadId(42)));
        assert_eq!(row_control_id("del-9001"), Some(DownloadId(9001)));
        assert_eq!(row_control_id("add-url-btn"), None);
        assert_eq!(row_control_id("flt-All"), None);
        assert_eq!(row_control_id("zip-close"), None);
        assert_eq!(row_control_id("url-not-a-number"), None);
    }

    #[test]
    fn row_id_cache_builds_exact_ids_and_keeps_handles_lazy() {
        let cache = RowIdCache::new(DownloadId(42), "movie.mkv");
        assert_eq!(cache.row_id.as_str(), "row-42");
        assert_eq!(cache.row_filename_id.as_str(), "row-filename-42");
        assert_eq!(cache.row_status_id.as_str(), "row-status-42");
        assert_eq!(cache.open_id.as_str(), "open-42");
        assert_eq!(cache.sha_id.as_str(), "sha-42");
        assert_eq!(cache.copy_id.as_str(), "cpy-42");
        assert_eq!(cache.reveal_id.as_str(), "rev-42");
        assert_eq!(cache.next_id.as_str(), "next-42");
        assert_eq!(cache.now_id.as_str(), "now-42");
        assert_eq!(cache.reauth_id.as_str(), "reauth-42");
        assert_eq!(cache.url_id.as_str(), "url-42");
        assert_eq!(cache.toggle_id.as_str(), "tog-42");
        assert_eq!(cache.delete_id.as_str(), "del-42");
        assert_eq!(cache.filename.as_str(), "movie.mkv");
        // Handles are created lazily by the render path, never in the cache constructor.
        assert!(cache.open_handle.is_none());
        assert!(cache.sha_handle.is_none());
        assert!(cache.copy_handle.is_none());
        assert!(cache.reveal_handle.is_none());
        assert!(cache.next_handle.is_none());
        assert!(cache.now_handle.is_none());
        assert!(cache.reauth_handle.is_none());
        assert!(cache.url_handle.is_none());
        assert!(cache.toggle_handle.is_none());
        assert!(cache.delete_handle.is_none());
        for control in [
            &cache.open_id,
            &cache.sha_id,
            &cache.copy_id,
            &cache.reveal_id,
            &cache.next_id,
            &cache.now_id,
            &cache.reauth_id,
            &cache.url_id,
            &cache.toggle_id,
            &cache.delete_id,
        ] {
            assert_eq!(row_control_id(control.as_str()), Some(DownloadId(42)));
        }
    }

    fn controls_for(status: DownloadStatus) -> RowControls {
        row_controls(&status, false, false)
    }

    #[test]
    fn row_controls_match_each_status_and_never_lookup_hidden_handles() {
        // Completed rows expose file actions; the copy button additionally needs a computed hash.
        let completed = controls_for(DownloadStatus::Completed);
        assert_eq!(
            completed,
            RowControls {
                open: true,
                sha: true,
                reveal: true,
                toggle: false,
                delete: true,
                ..RowControls::default()
            }
        );
        let completed_hash = row_controls(&DownloadStatus::Completed, false, true);
        assert!(completed_hash.copy);
        assert!(!completed.copy);

        // Finalizing: only the toggle shows, explicitly cancelling the remaining
        // post-processing steps (LG-001/LG-005); delete/open stay hidden until it ends.
        let finalizing = controls_for(DownloadStatus::Finalizing);
        assert!(finalizing.toggle, "cancel post-processing must be offered");
        assert!(!finalizing.delete && !finalizing.open && !finalizing.sha);

        // Queued rows offer next/start-now but no URL edit while waiting.
        let queued = controls_for(DownloadStatus::Queued);
        assert!(queued.next && queued.start_now && queued.toggle && queued.delete);
        assert!(!queued.open && !queued.update_url && !queued.reauth);

        // A plain running download can only be paused or removed.
        let downloading = controls_for(DownloadStatus::Downloading);
        assert!(downloading.toggle && downloading.delete);
        assert!(!downloading.open && !downloading.update_url && !downloading.next);
        assert!(!downloading.reauth);

        // An auth failure offers Re-auth and Update URL (it is not running).
        let auth_failure = controls_for(DownloadStatus::Failed {
            error: "HTTP 403 Forbidden".to_string(),
        });
        assert!(auth_failure.reauth && auth_failure.update_url && auth_failure.toggle);
        assert!(!auth_failure.open && !auth_failure.next);

        // A stale-cookie failure only offers Re-auth when the row actually carried cookies.
        let stale = DownloadStatus::Failed {
            error: "HTTP 404 Not Found".to_string(),
        };
        assert!(!row_controls(&stale, false, false).reauth);
        assert!(row_controls(&stale, true, false).reauth);
    }

    #[test]
    fn static_filter_and_speed_pill_ids_are_unique() {
        let mut ids: Vec<&str> = FILTER_CHIP_IDS.to_vec();
        ids.extend(SPEED_PILLS.iter().map(|(id, _, _)| *id));
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "duplicate static control ID");

        let mut speeds: Vec<u64> = SPEED_PILLS.iter().map(|(_, _, bps)| *bps).collect();
        speeds.sort_unstable();
        speeds.dedup();
        assert_eq!(speeds.len(), SPEED_PILLS.len(), "duplicate speed value");
    }

    #[test]
    fn toggle_action_pauses_queued_rows_and_resumes_without_start_now() {
        assert_eq!(toggle_action(true, false), ToggleAction::Pause);
        assert_eq!(toggle_action(false, true), ToggleAction::Pause);
        assert_eq!(toggle_action(false, false), ToggleAction::Resume);
    }

    #[test]
    fn reauth_is_not_offered_for_rate_limits_or_server_errors() {
        assert!(!offers_reauth("HTTP 429 Too Many Requests", true));
        assert!(!offers_reauth("HTTP 503 Service Unavailable", true));
        assert!(!offers_reauth("request header timeout after 30s", true));
        assert!(!offers_reauth("HTTP 429 Too Many Requests", false));
    }

    #[test]
    fn reauth_is_offered_for_auth_failures_and_cookie_rows() {
        assert!(offers_reauth("HTTP 403 Forbidden", false));
        assert!(offers_reauth("HTTP 401 Unauthorized", true));
        assert!(offers_reauth("HTTP 410 Gone", false));
        assert!(offers_reauth("server returned a web page", false));
        assert!(offers_reauth("HTTP 404 Not Found", true));
        assert!(!offers_reauth("HTTP 404 Not Found", false));
    }

    #[test]
    fn reauth_checks_mixed_case_errors_without_lowercasing() {
        assert!(!offers_reauth("HTTP 503 Service Unavailable", true));
        assert!(!offers_reauth("Too Many Requests", true));
        assert!(!offers_reauth("Request TIMED OUT", true));
        assert!(offers_reauth("COOKIE expired", false));
        assert!(offers_reauth("HTTP 403", true));
        assert!(offers_reauth("Web Page returned", false));
    }

    fn status_item(status: DownloadStatus) -> DownloadItem {
        (*map_item(1, status, "a.bin")).clone()
    }

    #[test]
    fn row_status_text_matches_previous_formatting_for_every_status() {
        let queued = status_item(DownloadStatus::Queued);
        assert_eq!(row_status_text(&queued, 0, false, 0, 100), "Queued");
        assert_eq!(
            row_status_text(&queued, 0, true, 9, 100),
            "Scheduled · starts 09:00"
        );

        let probing = status_item(DownloadStatus::Probing);
        assert_eq!(row_status_text(&probing, 0, false, 0, 100), "Connecting…");

        let mut downloading = status_item(DownloadStatus::Downloading);
        downloading.total_bytes = Some(1_048_576);
        downloading.downloaded_bytes = 524_288;
        downloading.eta_secs = Some(65);
        assert_eq!(
            row_status_text(&downloading, 1_048_576, false, 0, 100),
            format!(
                "{} · {} of {} · ETA {}",
                format_speed(1_048_576),
                format_bytes(524_288),
                format_bytes(1_048_576),
                format_eta(Some(65))
            )
        );
        downloading.total_bytes = None;
        downloading.eta_secs = None;
        assert_eq!(
            row_status_text(&downloading, 0, false, 0, 100),
            format!(
                "{} · {} of ? · ETA {}",
                format_speed(0),
                format_bytes(524_288),
                format_eta(None)
            )
        );

        let mut paused = status_item(DownloadStatus::Paused);
        paused.total_bytes = Some(2048);
        paused.downloaded_bytes = 1024;
        assert_eq!(
            row_status_text(&paused, 0, false, 0, 100),
            format!("Paused · {} of {}", format_bytes(1024), format_bytes(2048))
        );
        paused.total_bytes = None;
        assert_eq!(
            row_status_text(&paused, 0, false, 0, 100),
            format!("Paused · {} of ?", format_bytes(1024))
        );

        let mut finalizing = status_item(DownloadStatus::Finalizing);
        assert_eq!(
            row_status_text(&finalizing, 0, false, 0, 100),
            "Finalizing…"
        );
        finalizing.post_phase = Some(PostPhase::Hashing);
        finalizing.post_started_unix = Some(97);
        assert_eq!(
            row_status_text(&finalizing, 0, false, 0, 100),
            "Hashing… · 3s"
        );
        finalizing.post_phase = Some(PostPhase::Extracting);
        assert_eq!(row_status_text(&finalizing, 0, false, 0, 90), "Extracting…");

        let mut completed = status_item(DownloadStatus::Completed);
        completed.downloaded_bytes = 1024;
        completed.total_bytes = Some(2048);
        assert_eq!(
            row_status_text(&completed, 0, false, 0, 100),
            format!("Completed · {}", format_bytes(2048))
        );
        completed.extract_error = Some("skipped a.txt".to_string());
        assert_eq!(
            row_status_text(&completed, 0, false, 0, 100),
            format!(
                "Completed · {} · Extract: skipped a.txt",
                format_bytes(2048)
            )
        );
        completed.total_bytes = None;
        assert_eq!(
            row_status_text(&completed, 0, false, 0, 100),
            format!(
                "Completed · {} · Extract: skipped a.txt",
                format_bytes(1024)
            )
        );

        let failed = status_item(DownloadStatus::Failed {
            error: "HTTP 403 Forbidden".to_string(),
        });
        assert_eq!(
            row_status_text(&failed, 0, false, 0, 100),
            "Failed · HTTP 403 Forbidden"
        );
    }

    #[test]
    fn row_status_cache_reuses_unchanged_inputs_and_updates_on_change() {
        let mut item = status_item(DownloadStatus::Downloading);
        item.total_bytes = Some(1_048_576);
        item.downloaded_bytes = 1024;
        item.eta_secs = Some(30);
        let key = RowStatusCache::capture(&item, 2048, true, 7, 100);
        assert!(key.matches(&item, 2048, true, 7, 100));
        assert!(!key.matches(&item, 4096, true, 7, 100), "speed change");
        // Downloading text ignores schedule flags and the render clock; changing only those
        // inputs must NOT invalidate the cached string.
        assert!(
            key.matches(&item, 2048, false, 7, 100),
            "unrelated schedule flag must not invalidate downloading text"
        );
        assert!(
            key.matches(&item, 2048, true, 8, 101),
            "unrelated start hour/clock must not invalidate downloading text"
        );
        item.downloaded_bytes = 2048;
        assert!(!key.matches(&item, 2048, true, 7, 100), "downloaded change");
        item.downloaded_bytes = 1024;
        item.total_bytes = Some(2048);
        assert!(!key.matches(&item, 2048, true, 7, 100), "total change");
        item.total_bytes = Some(1_048_576);
        item.eta_secs = Some(60);
        assert!(!key.matches(&item, 2048, true, 7, 100), "eta change");

        let failed = status_item(DownloadStatus::Failed {
            error: "HTTP 403".to_string(),
        });
        let failed_key = RowStatusCache::capture(&failed, 0, false, 0, 100);
        assert!(failed_key.matches(&failed, 0, false, 0, 100));
        assert!(!failed_key.matches(
            &status_item(DownloadStatus::Failed {
                error: "HTTP 401".to_string()
            }),
            0,
            false,
            0,
            100
        ));

        let mut completed = status_item(DownloadStatus::Completed);
        let completed_key = RowStatusCache::capture(&completed, 0, false, 0, 100);
        assert!(completed_key.matches(&completed, 0, false, 0, 100));
        completed.extract_error = Some("partial".to_string());
        assert!(
            !completed_key.matches(&completed, 0, false, 0, 100),
            "extract error change"
        );

        let mut finalizing = status_item(DownloadStatus::Finalizing);
        finalizing.post_phase = Some(PostPhase::Hashing);
        finalizing.post_started_unix = Some(95);
        let fin_key = RowStatusCache::capture(&finalizing, 0, false, 0, 100);
        assert!(fin_key.matches(&finalizing, 0, false, 0, 100));
        assert!(
            !fin_key.matches(&finalizing, 0, false, 0, 101),
            "elapsed second change"
        );
        finalizing.post_started_unix = None;
        assert!(
            !fin_key.matches(&finalizing, 0, false, 0, 100),
            "post start change"
        );
        finalizing.post_phase = None;
        assert!(
            !fin_key.matches(&finalizing, 0, false, 0, 100),
            "phase change"
        );

        let queued = status_item(DownloadStatus::Queued);
        let queued_key = RowStatusCache::capture(&queued, 0, false, 12, 100);
        assert!(queued_key.matches(&queued, 0, false, 12, 100));
        assert!(
            !queued_key.matches(&queued, 0, true, 12, 100),
            "schedule wait change"
        );
        assert!(
            !queued_key.matches(&queued, 0, false, 13, 100),
            "start hour change"
        );
    }

    fn zip_entry(name: &str, method: u16, flags: u16, is_dir: bool) -> RemoteZipEntry {
        RemoteZipEntry {
            name: name.to_string(),
            compressed_size: 10,
            uncompressed_size: 10,
            is_dir,
            is_symlink: false,
            method,
            local_header_offset: 0,
            flags,
            crc32: 0,
        }
    }

    #[test]
    fn zip_preview_urls_are_detected_case_insensitively() {
        assert!(looks_like_zip_url("https://example.com/a.ZIP"));
        assert!(looks_like_zip_url("https://example.com/a.zip?token=1#frag"));
        assert!(!looks_like_zip_url("https://example.com/a.zipped"));
        assert!(!looks_like_zip_url("https://example.com/a.tar.gz"));
    }

    #[test]
    fn zip_selection_skips_directories_and_unsupported_entries() {
        let mut controller = ZipPreviewController::new();
        let (_, _) = controller.open("url".into(), "a.zip".into(), HeaderMap::new());
        let state = controller.current_mut().expect("preview");
        state.entries = vec![
            zip_entry("docs/", 0, 0, true),
            zip_entry("a.txt", 0, 0, false),
            zip_entry("a.txt.deflate", 8, 0, false),
            zip_entry("encrypted.bin", 8, 1, false),
            zip_entry("legacy.lzma", 14, 0, false),
        ];
        state.select_all();

        let picked = state.selected_entries();
        assert_eq!(picked.len(), 2);
        assert_eq!(picked[0].name, "a.txt");
        assert_eq!(picked[1].name, "a.txt.deflate");
    }

    #[test]
    fn hash_state_is_computed_without_expected_digest() {
        assert_eq!(
            decide_hash_state(Some(HASH_A), None),
            HashVerifyState::Computed(SharedString::new_static(HASH_A))
        );
    }

    #[test]
    fn hash_state_compares_against_expected_digest() {
        assert_eq!(
            decide_hash_state(Some(HASH_A), Some(HASH_A)),
            HashVerifyState::Verified
        );
        assert_eq!(
            decide_hash_state(Some(HASH_A), Some(&HASH_A.to_ascii_uppercase())),
            HashVerifyState::Verified
        );
        assert_eq!(
            decide_hash_state(Some(HASH_A), Some(HASH_B)),
            HashVerifyState::Mismatch
        );
        assert_eq!(
            decide_hash_state(None, Some(HASH_A)),
            HashVerifyState::Error
        );
        assert_eq!(decide_hash_state(None, None), HashVerifyState::Error);
    }

    /// Regression for the false Mismatch/Verified loop: after verifying file A without an expected
    /// digest, the clipboard still holds whatever the user copied (never A's digest), so verifying
    /// file B must not compare B against A.
    #[test]
    fn verifying_two_files_without_clipboard_hash_never_cross_compares() {
        let clipboard: Option<&str> = Some("https://example.com/file.zip");
        let expected = usable_clipboard_hash(clipboard, None);
        assert_eq!(expected, None);
        assert_eq!(
            decide_hash_state(Some(HASH_A), expected.as_deref()),
            HashVerifyState::Computed(SharedString::new_static(HASH_A))
        );
        assert_eq!(
            decide_hash_state(Some(HASH_B), expected.as_deref()),
            HashVerifyState::Computed(SharedString::new_static(HASH_B))
        );
    }

    #[test]
    fn clipboard_hash_from_user_is_used_but_our_own_copy_is_ignored() {
        let text = format!("sha256: {}", HASH_A.to_ascii_uppercase());
        // A digest copied from a download page is the expected value (lower-cased by the extractor).
        assert_eq!(
            usable_clipboard_hash(Some(&text), None),
            Some(HASH_A.to_string())
        );
        assert_eq!(
            usable_clipboard_hash(Some(&text), Some(HASH_B)),
            Some(HASH_A.to_string())
        );
        // The digest we put there via "Copy hash" must not be taken as the next file's expectation.
        assert_eq!(usable_clipboard_hash(Some(HASH_A), Some(HASH_A)), None);
        assert_eq!(usable_clipboard_hash(None, None), None);
        assert_eq!(usable_clipboard_hash(Some("no hash here"), None), None);
    }

    #[test]
    fn a_clipboard_hash_is_bound_to_a_single_url_only() {
        // AIO P3-7: a multi-URL paste has no unambiguous file for the digest.
        assert_eq!(
            expected_hash_for_urls(1, Some(HASH_A), None),
            Some(HASH_A.to_string())
        );
        assert_eq!(expected_hash_for_urls(2, Some(HASH_A), None), None);
        assert_eq!(expected_hash_for_urls(0, Some(HASH_A), None), None);
        assert_eq!(expected_hash_for_urls(1, None, None), None);
    }

    #[test]
    fn the_clipboard_chip_matches_rows_on_the_canonical_url() {
        let known = [
            "https://example.com/file.zip",
            "https://example.com:443/other.zip#old",
        ];
        assert!(clipboard_url_is_listed(
            "https://EXAMPLE.com:443/file.zip#new",
            known.iter().copied()
        ));
        assert!(clipboard_url_is_listed(
            "https://example.com/other.zip",
            known.iter().copied()
        ));
        assert!(!clipboard_url_is_listed(
            "https://example.com/third.zip",
            known.iter().copied()
        ));
        assert!(!clipboard_url_is_listed("not a url", known.iter().copied()));
    }

    #[test]
    fn speed_limit_input_is_validated_and_floored() {
        assert_eq!(parse_speed_limit_mb("0"), Ok(0));
        assert_eq!(parse_speed_limit_mb(" 2 "), Ok(2 * 1024 * 1024));
        assert_eq!(parse_speed_limit_mb("1,5"), Ok(1_572_864));
        assert_eq!(parse_speed_limit_mb("0.5"), Ok(524_288));
        // Tiny positive values would stall downloads: raised to the floor.
        assert_eq!(parse_speed_limit_mb("0.00001"), Ok(MIN_CUSTOM_LIMIT_BPS));
        for bad in ["", "abc", "-1", "-0.5", "NaN", "inf", "1e400", "2000000"] {
            assert!(
                parse_speed_limit_mb(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn recent_set_is_bounded_and_deduplicated() {
        let mut set = RecentSet::new(3);
        for v in ["a", "b", "a", "c", "d"] {
            set.insert(v.to_string());
        }
        // "a" was inserted first and evicted when "d" arrived; the duplicate "a" did not refresh it.
        assert!(!set.contains("a"));
        assert!(set.contains("b") && set.contains("c") && set.contains("d"));
        assert_eq!(set.order.len(), 3);
    }

    #[test]
    fn delete_requires_armed_confirmation() {
        // First click only arms; nothing is removed yet.
        assert_eq!(
            delete_click_action(false, false, None),
            DeleteClick::Arm { delete_disk: false }
        );
        assert_eq!(
            delete_click_action(true, false, None),
            DeleteClick::Arm { delete_disk: false }
        );
        // Shift on a completed row arms disk deletion.
        assert_eq!(
            delete_click_action(true, true, None),
            DeleteClick::Arm { delete_disk: true }
        );
        // Shift on a running/queued row never touches the disk.
        assert_eq!(
            delete_click_action(false, true, None),
            DeleteClick::Arm { delete_disk: false }
        );
        // Second click removes with the armed intent.
        assert_eq!(
            delete_click_action(true, false, Some(true)),
            DeleteClick::Remove { delete_disk: true }
        );
        assert_eq!(
            delete_click_action(false, true, Some(false)),
            DeleteClick::Remove { delete_disk: false }
        );
    }

    #[test]
    fn snapshot_notify_gating_skips_unchanged_and_inactive_frames() {
        let prev = EngineSnapshot::default();
        // Unchanged + inactive: skip. Unchanged + active + no speed change: skip.
        assert!(!main_snapshot_should_notify(
            &prev,
            &prev.clone(),
            false,
            false,
            false
        ));
        assert!(!main_snapshot_should_notify(
            &prev,
            &prev.clone(),
            false,
            false,
            true
        ));
        // Any visible delta or speed change repaints while active.
        assert!(main_snapshot_should_notify(
            &prev,
            &prev.clone(),
            true,
            false,
            true
        ));
        let mut progressed = prev.clone();
        progressed.aggregate_progress = Some(0.5);
        assert!(main_snapshot_should_notify(
            &prev,
            &progressed,
            false,
            false,
            true
        ));
        assert!(!main_snapshot_should_notify(
            &prev,
            &progressed,
            false,
            false,
            false
        ));
        // Structural changes repaint even while inactive.
        assert!(main_snapshot_should_notify(
            &prev,
            &prev.clone(),
            false,
            true,
            false
        ));
    }

    #[test]
    fn clear_completed_requires_armed_confirmation() {
        // First click only arms; the second click clears.
        assert_eq!(clear_click_action(false), ClearClick::Arm);
        assert_eq!(clear_click_action(true), ClearClick::Clear);
    }

    #[test]
    fn add_each_reports_only_failed_urls() {
        let urls = vec![
            "http://a/".to_string(),
            "http://bad/".to_string(),
            "http://c/".to_string(),
        ];
        let mut seen = Vec::new();
        let failed = add_each(urls, |u| {
            seen.push(u.to_string());
            if u.contains("bad") {
                Err("boom".to_string())
            } else {
                Ok(())
            }
        });
        assert_eq!(seen.len(), 3, "a failure must not stop later URLs");
        assert_eq!(
            failed,
            vec![("http://bad/".to_string(), "boom".to_string())]
        );
        assert!(add_each(vec!["http://a/".to_string()], |_| Ok(())).is_empty());
    }

    #[test]
    fn shortcut_text_yields_only_http_urls() {
        assert_eq!(
            parse_internet_shortcut_text("[InternetShortcut]\r\nURL=https://example.com/a.zip\r\n"),
            Some("https://example.com/a.zip".to_string())
        );
        assert_eq!(
            parse_internet_shortcut_text("\u{feff}URL= http://example.com/x \n"),
            Some("http://example.com/x".to_string())
        );
        assert_eq!(
            parse_internet_shortcut_text("URL=file:///c:/secret\nURL=ftp://h/x"),
            None
        );
        assert_eq!(parse_internet_shortcut_text("[InternetShortcut]"), None);
    }

    #[test]
    fn shortcut_file_read_is_size_capped() {
        let dir = std::env::temp_dir().join(format!("leanget_url_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let small = dir.join("small.url");
        fs::write(
            &small,
            "[InternetShortcut]\nURL=https://example.com/f.iso\n",
        )
        .expect("write");
        assert_eq!(
            parse_internet_shortcut(&small),
            Some("https://example.com/f.iso".to_string())
        );

        // URL line only after the cap: must not be read (file would otherwise be slurped whole).
        let big = dir.join("big.url");
        let mut body = "#".repeat(65 * 1024 + 16);
        body.push_str("\nURL=https://example.com/late.iso\n");
        fs::write(&big, body).expect("write");
        assert_eq!(parse_internet_shortcut(&big), None);

        // Missing file is a clean None, not a panic.
        assert_eq!(parse_internet_shortcut(&dir.join("missing.url")), None);
    }
}

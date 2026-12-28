use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, FocusHandle, SharedString};

use crate::core::hash::extract_sha256_from_text;
use crate::core::http::canonical_url;
use crate::core::model::{DownloadId, DownloadItem, DownloadStatus, EngineSnapshot, PostPhase};
use crate::ui::{
    completed_issue, display_bytes_key, finalizing_label, push_format_bytes, push_format_eta,
    push_format_speed,
};

use super::{MAX_CUSTOM_LIMIT_MB_S, MIN_CUSTOM_LIMIT_BPS, MainView};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HashVerifyState {
    Computing,
    Verified,
    Mismatch,
    Computed(SharedString),
    Error,
}

/// Decides the SHA-256 row state from the computed digest and an optional expected digest.
/// `computed` is `None` when hashing failed. Never touches the clipboard.
pub(super) fn decide_hash_state(computed: Option<&str>, expected: Option<&str>) -> HashVerifyState {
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
pub(super) fn usable_clipboard_hash(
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
pub(super) fn expected_hash_for_urls(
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
pub(super) const CLIPBOARD_SCAN_CAP: usize = 64 * 1024;

pub(super) fn clipboard_scan_prefix(text: &str) -> &str {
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
pub(super) fn clipboard_fingerprint(text: &str) -> (usize, u64) {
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
pub(super) fn clipboard_url_is_listed<'a>(
    url: &str,
    known_urls: impl Iterator<Item = &'a str>,
) -> bool {
    let Some(candidate) = canonical_url(url) else {
        return false;
    };
    known_urls.into_iter().any(|known| {
        known == candidate || canonical_url(known).as_deref() == Some(candidate.as_str())
    })
}

/// Parses the custom speed box (MB/s, `,` or `.` decimal). `0` means unlimited; tiny positive
/// values are raised to [`MIN_CUSTOM_LIMIT_BPS`].
pub(super) fn parse_speed_limit_mb(raw: &str) -> Result<u64, String> {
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
pub(super) struct RecentSet {
    cap: usize,
    pub(super) order: VecDeque<String>,
}

impl RecentSet {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            order: VecDeque::new(),
        }
    }

    pub(super) fn contains(&self, value: &str) -> bool {
        self.order.iter().any(|v| v == value)
    }

    pub(super) fn insert(&mut self, value: String) {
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
pub(super) enum DeleteClick {
    /// First click on a row: show "Confirm delete" and wait.
    Arm { delete_disk: bool },
    /// Remove the row, also deleting the file from disk when `delete_disk` is set.
    Remove { delete_disk: bool },
}

/// Every delete needs an explicit second click. Shift-click on a completed row additionally
/// arms removal of the file from disk; active/queued rows never touch the disk.
pub(super) fn delete_click_action(
    is_completed: bool,
    shift: bool,
    armed: Option<bool>,
) -> DeleteClick {
    match armed {
        Some(delete_disk) => DeleteClick::Remove { delete_disk },
        None => DeleteClick::Arm {
            delete_disk: is_completed && shift,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClearClick {
    /// First click only arms ("Confirm clear"); nothing is cleared yet.
    Arm,
    /// Second click executes the clear.
    Clear,
}

/// "Clear completed" needs an explicit second click, like row delete, so a stray click or
/// keyboard activation cannot wipe the completed list in one step (files are untouched).
pub(super) fn clear_click_action(armed: bool) -> ClearClick {
    if armed {
        ClearClick::Clear
    } else {
        ClearClick::Arm
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToggleAction {
    Pause,
    Resume,
}

/// Queued rows can be paused, but resuming them must go through the queue. `start_now` is a
/// separate user choice ("Start now") because it bypasses `max_concurrent` and the schedule.
pub(super) fn toggle_action(is_running: bool, is_queued: bool) -> ToggleAction {
    if is_running || is_queued {
        ToggleAction::Pause
    } else {
        ToggleAction::Resume
    }
}

/// Adds every URL via `add`, returning the URLs that failed together with their error text so the
/// caller can keep only those in the input box (resubmitting must not re-add the successes).
#[cfg(test)]
pub(super) fn add_each(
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusFilter {
    All,
    Active,
    Paused,
    Completed,
    Failed,
}

impl StatusFilter {
    pub(super) fn matches(self, status: &DownloadStatus) -> bool {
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
pub(super) enum RowIndexMap {
    Identity(usize),
    // `Arc` so a cache hit clones the refcount only, not every filtered index.
    Filtered(Arc<[usize]>),
}

impl RowIndexMap {
    pub(super) fn build(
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
                .collect::<Vec<_>>()
                .into(),
        )
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Identity(len) => *len,
            Self::Filtered(indices) => indices.len(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn get(&self, ix: usize) -> Option<usize> {
        match self {
            Self::Identity(len) => (ix < *len).then_some(ix),
            Self::Filtered(indices) => indices.get(ix).copied(),
        }
    }
}

/// Cache key for the rendered `RowIndexMap`: the trimmed search query, the status
/// filter and the snapshot's `content_revision`. The revision bumps on every row
/// status/filename/membership change, so a hit can never serve a stale filtered
/// list after a status-only change (the failure mode of an `ids_revision` key).
pub(super) type RowIndexCacheKey = (String, StatusFilter, u64);

/// Whether a cached `RowIndexMap` may be reused for this frame (clipboard-cache
/// pattern): all three key parts must match exactly.
pub(super) fn row_index_cache_hit(
    key: &RowIndexCacheKey,
    query: &str,
    filter: StatusFilter,
    content_revision: u64,
) -> bool {
    key.0 == query && key.1 == filter && key.2 == content_revision
}

/// Visible-row count next to the filename filter field: matches vs total rows.
pub(super) fn filter_hit_count_text(visible: usize, total: usize) -> String {
    format!("{visible} of {total}")
}

/// Filename matches for `query` hidden solely by the status filter (R15 P3): rows whose
/// filename matches but whose status does not pass `filter`. An empty query matches every
/// filename, so it hides nothing for the no-match message and counts as 0.
pub(super) fn filename_matches_hidden_by_status_filter(
    items: &VecDeque<Arc<DownloadItem>>,
    filter: StatusFilter,
    query: &str,
) -> usize {
    if query.is_empty() {
        return 0;
    }
    items
        .iter()
        .filter(|item| {
            !filter.matches(&item.status)
                && crate::ui::contains_ascii_case_insensitive(&item.filename, query)
        })
        .count()
}

/// Empty-filter message: the search matches filenames only, so say so honestly instead of
/// implying the query searched URLs or other row text. When filename matches exist but the
/// status filter hides them, name that count instead of falsely claiming no filename matches.
pub(super) fn no_match_message(query: &str, hidden_by_status: usize) -> String {
    if hidden_by_status > 0 {
        let noun = if hidden_by_status == 1 {
            "match"
        } else {
            "matches"
        };
        format!(
            "No filenames match \"{query}\" in the current filter — {hidden_by_status} filename {noun} hidden by the status filter."
        )
    } else {
        format!("No filenames match \"{query}\". The filter checks filenames only.")
    }
}

/// Visible position of `id` under `map`, if the row is currently shown.
pub(super) fn visible_index_of_id(
    map: &RowIndexMap,
    items: &VecDeque<Arc<DownloadItem>>,
    id: DownloadId,
) -> Option<usize> {
    (0..map.len()).find(|&visible_ix| {
        map.get(visible_ix)
            .and_then(|row_ix| items.get(row_ix))
            .is_some_and(|item| item.id == id)
    })
}

/// Scroll-to-first-match arms only on the empty -> non-empty query transition with a
/// visible match, not on every keystroke while a query is already present.
pub(super) fn query_became_nonempty(
    was_nonempty: bool,
    is_nonempty: bool,
    visible_len: usize,
) -> bool {
    !was_nonempty && is_nonempty && visible_len > 0
}

/// Whether a fresh engine snapshot should repaint the full window (LG-008). Structural
/// changes (membership, completions, the power countdown) always repaint; while the window
/// is inactive they are the only repaint reason; while active, any visible summary or
/// smoothed-speed change repaints, and a fully unchanged snapshot is skipped.
pub(super) fn main_snapshot_should_notify(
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

/// Minimum spacing between snapshot-driven repaints while the Settings panel is open
/// (LG-R19-101, mirrors the `DETAIL_NOTIFY_MIN_INTERVAL` pattern in `mini_view`).
pub(super) const SETTINGS_NOTIFY_MIN_INTERVAL: Duration = Duration::from_secs(1);

/// Whether a snapshot-driven `cx.notify()` may fire (LG-R19-101). With Settings closed
/// this always allows, so the main list keeps its full 20 Hz behavior unchanged; with
/// Settings open it allows at most once per [`SETTINGS_NOTIFY_MIN_INTERVAL`].
/// Tradeoff: while Settings is open, the updates hint and the taskbar progress refresh
/// run at ≤1 Hz instead of 20 Hz — settings interactions themselves are unaffected
/// (they notify promptly via `cx.observe(settings_view)` in `MainView::new`).
pub(super) fn settings_notify_allowed(
    show_settings: bool,
    last_notify: Option<Instant>,
    now: Instant,
) -> bool {
    if !show_settings {
        return true;
    }
    match last_notify {
        None => true,
        Some(last) => now
            .checked_duration_since(last)
            .is_some_and(|elapsed| elapsed >= SETTINGS_NOTIFY_MIN_INTERVAL),
    }
}

/// Parses the download id out of a per-row focus-handle key (`open-42`, `del-42`, ...).
pub(super) fn row_control_id(key: &str) -> Option<DownloadId> {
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
pub(super) fn looks_like_zip_url(url: &str) -> bool {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let path = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    path.to_ascii_lowercase().ends_with(".zip")
}

/// Whether a failed row should offer "Re-auth" (reopen the page to refresh login/cookies).
///
/// Explicit auth statuses and spelled-out auth phrases always qualify. A row that carried
/// cookies only qualifies for other errors that a fresh login could plausibly fix, not for
/// transient server-side failures such as `429 Too Many Requests` or `5xx`, where
/// re-authenticating changes nothing.
pub(super) fn offers_reauth(error: &str, had_cookies: bool) -> bool {
    if error.contains("401")
        || error.contains("403")
        || error.contains("407")
        || error.contains("410")
        || crate::ui::contains_ascii_case_insensitive(error, "cookie")
        || crate::ui::contains_ascii_case_insensitive(error, "web page")
        || crate::ui::contains_ascii_case_insensitive(error, "unauthorized")
        || crate::ui::contains_ascii_case_insensitive(error, "forbidden")
        || crate::ui::contains_ascii_case_insensitive(error, "access denied")
        || crate::ui::contains_ascii_case_insensitive(error, "login required")
        || crate::ui::contains_ascii_case_insensitive(error, "proxy authentication")
        || crate::ui::contains_ascii_case_insensitive(error, "proxy-auth")
    {
        return true;
    }
    if !had_cookies {
        return false;
    }
    let transient_status = [
        "http 408", "http 429", "http 500", "http 502", "http 503", "http 504",
    ]
    .iter()
    .any(|needle| crate::ui::contains_ascii_case_insensitive(error, needle))
        || crate::ui::contains_ascii_case_insensitive(error, "too many requests")
        || crate::ui::contains_ascii_case_insensitive(error, "timeout")
        || crate::ui::contains_ascii_case_insensitive(error, "timed out");
    !transient_status
}

/// Which per-row buttons `render_download_row` must create. Hidden buttons get no focus handle,
/// so a 20 Hz repaint never formats an ID for a control the row does not show.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct RowControls {
    pub(super) open: bool,
    pub(super) sha: bool,
    pub(super) copy: bool,
    pub(super) reveal: bool,
    pub(super) next: bool,
    pub(super) start_now: bool,
    pub(super) reauth: bool,
    pub(super) update_url: bool,
    pub(super) toggle: bool,
    pub(super) delete: bool,
}

pub(super) fn row_controls(
    status: &DownloadStatus,
    had_cookies: bool,
    show_copy_hash: bool,
) -> RowControls {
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
pub(super) struct RowIdCache {
    pub(super) row_id: SharedString,
    pub(super) row_filename_id: SharedString,
    pub(super) row_status_id: SharedString,
    pub(super) open_id: SharedString,
    pub(super) sha_id: SharedString,
    pub(super) copy_id: SharedString,
    pub(super) reveal_id: SharedString,
    pub(super) next_id: SharedString,
    pub(super) now_id: SharedString,
    pub(super) reauth_id: SharedString,
    pub(super) url_id: SharedString,
    pub(super) toggle_id: SharedString,
    pub(super) delete_id: SharedString,
    pub(super) filename: SharedString,
    pub(super) status_text: SharedString,
    pub(super) status_key: Option<RowStatusCache>,
    pub(super) open_handle: Option<FocusHandle>,
    pub(super) sha_handle: Option<FocusHandle>,
    pub(super) copy_handle: Option<FocusHandle>,
    pub(super) reveal_handle: Option<FocusHandle>,
    pub(super) next_handle: Option<FocusHandle>,
    pub(super) now_handle: Option<FocusHandle>,
    pub(super) reauth_handle: Option<FocusHandle>,
    pub(super) url_handle: Option<FocusHandle>,
    pub(super) toggle_handle: Option<FocusHandle>,
    pub(super) delete_handle: Option<FocusHandle>,
}

impl RowIdCache {
    pub(super) fn new(id: DownloadId, filename: &str) -> Self {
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
pub(super) enum RowStatusCache {
    Queued {
        schedule_waiting: bool,
        start_hour: u8,
    },
    Probing,
    // Byte inputs key on `display_bytes_key`, so sub-display progress ticks
    // (e.g. 1024 -> 1025, both "1 KB") hit the cached status text.
    Downloading {
        shown_speed_bps: u64,
        downloaded: (u8, u64),
        total: Option<(u8, u64)>,
        eta_secs: Option<u64>,
    },
    Paused {
        downloaded: (u8, u64),
        total: Option<(u8, u64)>,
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
        sha256_verified: Option<bool>,
        sha256_error: Option<String>,
        recycle_error: Option<String>,
        expected_sha256: bool,
    },
    Failed {
        error: String,
    },
}

/// Effective clock for the `Finalizing` cache key. `finalizing_label` is constant while
/// `post_started_unix` is `None` (no elapsed suffix), so wall-clock ticks must not
/// invalidate the cached label; with a start time the elapsed display needs the tick.
fn finalizing_cache_now(post_started_unix: Option<u64>, now_unix: u64) -> u64 {
    if post_started_unix.is_none() {
        0
    } else {
        now_unix
    }
}

impl RowStatusCache {
    pub(super) fn capture(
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
                downloaded: display_bytes_key(item.downloaded_bytes),
                total: item.total_bytes.map(display_bytes_key),
                eta_secs: item.eta_secs,
            },
            DownloadStatus::Paused => Self::Paused {
                downloaded: display_bytes_key(item.downloaded_bytes),
                total: item.total_bytes.map(display_bytes_key),
            },
            DownloadStatus::Finalizing => Self::Finalizing {
                post_phase: item.post_phase,
                post_started_unix: item.post_started_unix,
                now_unix: finalizing_cache_now(item.post_started_unix, now_unix),
            },
            DownloadStatus::Completed => Self::Completed {
                downloaded: item.downloaded_bytes,
                total: item.total_bytes,
                extract_error: item.extract_error.clone(),
                sha256_verified: item.sha256_verified,
                sha256_error: item.sha256_error.clone(),
                recycle_error: item.recycle_error.clone(),
                expected_sha256: item.expected_sha256.is_some(),
            },
            DownloadStatus::Failed { error } => Self::Failed {
                error: error.clone(),
            },
        }
    }

    pub(super) fn matches(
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
                    && *downloaded == display_bytes_key(item.downloaded_bytes)
                    && *total == item.total_bytes.map(display_bytes_key)
                    && *eta_secs == item.eta_secs
            }
            (Self::Paused { downloaded, total }, DownloadStatus::Paused) => {
                *downloaded == display_bytes_key(item.downloaded_bytes)
                    && *total == item.total_bytes.map(display_bytes_key)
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
                    && *cached_now == finalizing_cache_now(item.post_started_unix, now_unix)
            }
            (
                Self::Completed {
                    downloaded,
                    total,
                    extract_error,
                    sha256_verified,
                    sha256_error,
                    recycle_error,
                    expected_sha256,
                },
                DownloadStatus::Completed,
            ) => {
                *downloaded == item.downloaded_bytes
                    && *total == item.total_bytes
                    && extract_error.as_deref() == item.extract_error.as_deref()
                    && *sha256_verified == item.sha256_verified
                    && sha256_error.as_deref() == item.sha256_error.as_deref()
                    && recycle_error.as_deref() == item.recycle_error.as_deref()
                    && *expected_sha256 == item.expected_sha256.is_some()
            }
            (Self::Failed { error }, DownloadStatus::Failed { error: current }) => error == current,
            _ => false,
        }
    }
}

/// Exact status text for one download row (free of GPUI types so it is unit-testable).
/// Writes into one `String` with the single-buffer formatters (P-21), avoiding intermediate
/// `format_bytes`/`format_speed`/`format_eta` allocations.
pub(super) fn row_status_text(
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
            if let Some(issue) = completed_issue(item) {
                out.push_str(" · ");
                out.push_str(&issue);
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
pub(super) fn row_focus_handle(
    slot: &mut Option<FocusHandle>,
    cx: &mut Context<MainView>,
) -> FocusHandle {
    if let Some(handle) = slot.as_ref() {
        return handle.clone();
    }
    let handle = cx.focus_handle().tab_stop(true);
    *slot = Some(handle.clone());
    handle
}

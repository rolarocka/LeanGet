use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DownloadId(pub u64);

/// LG-R15-006: outcome of an add that may have been absorbed by URL dedup
/// (LG-R13-005). `AlreadyQueued` carries the pre-existing row's id — callers
/// must not present it as a newly started download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Created(DownloadId),
    AlreadyQueued(DownloadId),
}

impl AddOutcome {
    pub fn id(self) -> DownloadId {
        match self {
            Self::Created(id) | Self::AlreadyQueued(id) => id,
        }
    }

    pub fn is_already_queued(self) -> bool {
        matches!(self, Self::AlreadyQueued(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Queued,
    Probing,
    Downloading,
    Paused,
    /// The finished file is in place; SHA-256 and extraction are still running. Saved as
    /// `Completed`, so an older build can read the state file;
    /// `PersistedState::post_processing` remembers the unfinished work.
    #[serde(rename(serialize = "Completed"))]
    Finalizing,
    Completed,
    Failed {
        error: String,
    },
}

impl DownloadStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Probing | Self::Downloading | Self::Finalizing)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed)
    }
}

/// Which post-processing step a `Finalizing` row is currently in (LG-011). Memory-only:
/// after a restart the phase is re-derived by re-running the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostPhase {
    Hashing,
    Extracting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentState {
    pub index: u8,
    /// Inclusive start byte offset.
    pub start: u64,
    /// Inclusive end byte offset.
    pub end: u64,
    pub downloaded: u64,
}

impl SegmentState {
    pub fn total_len(&self) -> u64 {
        self.end.saturating_sub(self.start).saturating_add(1)
    }

    pub fn next_offset(&self) -> u64 {
        self.start.saturating_add(self.downloaded)
    }

    pub fn is_complete(&self) -> bool {
        self.downloaded >= self.total_len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartMeta {
    pub url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub total_bytes: Option<u64>,
    pub supports_ranges: bool,
    pub segments: Vec<SegmentState>,
}

impl PartMeta {
    /// True when the recorded segments tile `0..total_bytes` without gaps or overlaps and no
    /// segment claims more downloaded bytes than its length. This validates the *claimed*
    /// progress only: it cannot prove the bytes were physically written (a planted `.meta`
    /// plus a same-length `.part` can still claim completion). Local write access to the
    /// download folder already implies writing the target, so that stays out of the threat
    /// model; the check exists to reject corrupt/poisoned metadata and counter bugs.
    pub fn segments_form_partition(&self) -> bool {
        if !self.supports_ranges {
            return self.segments.is_empty();
        }
        let Some(total) = self.total_bytes else {
            return false;
        };
        if total == 0 {
            return self.segments.is_empty();
        }
        if self.segments.is_empty() {
            return false;
        }
        let mut spans: Vec<(u64, u64)> = self
            .segments
            .iter()
            .map(|segment| (segment.start, segment.end))
            .collect();
        spans.sort_unstable();
        let mut next_start = 0u64;
        for &(start, end) in &spans {
            if end < start || start != next_start {
                return false;
            }
            let Some(next) = end.checked_add(1) else {
                return false;
            };
            next_start = next;
        }
        next_start == total
            && self
                .segments
                .iter()
                .all(|segment| segment.downloaded <= segment.total_len())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadItem {
    pub id: DownloadId,
    pub url: String,
    pub filename: String,
    pub target_path: PathBuf,
    pub part_path: PathBuf,
    pub meta_path: PathBuf,
    pub status: DownloadStatus,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub supports_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
    /// Session cookies forwarded by the browser. They are credentials, so they live in memory
    /// only: never written to `state.toml`. Consequence: a cookie-authenticated download that is
    /// resumed after an app restart must be re-added from the browser. `default` keeps old state
    /// files that still contain the key loadable.
    #[serde(default, skip_serializing)]
    pub cookies: Option<String>,
    /// True when the download was created with browser cookies, so after an app restart (when
    /// `cookies` is `None`) resume fails cleanly instead of probing unauthenticated and wiping
    /// `.part`/`.meta`.
    #[serde(default)]
    pub had_cookies: bool,
    /// `Authorization: Basic ...` decoded from URL userinfo at ingestion (LG-019). A
    /// credential like the session cookies, so memory-only: never written to `state.toml`
    /// or `.leanget.meta`. The persisted `url` never carries userinfo; after a restart the
    /// download simply runs unauthenticated (and fails cleanly on 401) unless re-added.
    #[serde(default, skip_serializing)]
    pub url_auth_header: Option<String>,
    /// True when the URL carried userinfo credentials (see `url_auth_header`).
    #[serde(default)]
    pub had_url_auth: bool,
    /// Current post-processing step while `Finalizing` (LG-011), memory-only.
    #[serde(default, skip_serializing)]
    pub post_phase: Option<PostPhase>,
    /// Unix seconds when the current post-processing run started (LG-011 elapsed), memory-only.
    #[serde(default, skip_serializing)]
    pub post_started_unix: Option<u64>,
    pub created_at_unix: u64,
    #[serde(default)]
    pub segment_progress: Vec<f32>,
    /// Optional expected SHA-256 hex digest (auto-verified upon completion when present).
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// Outcome of post-download automatic SHA-256 check (`Some(true)` = match, `Some(false)` = mismatch).
    #[serde(default)]
    pub sha256_verified: Option<bool>,
    /// Why the requested SHA-256 check could not run (unreadable file, locked disk, failed
    /// worker task). Redacted before it is stored, so the row can show a failure instead of the
    /// plain "SHA256" chip. Persisted with the row so it survives a restart.
    #[serde(default)]
    pub sha256_error: Option<String>,
    /// Why auto-extraction did not produce a complete folder (failure or
    /// skipped entries), redacted before storing. Persisted like
    /// `sha256_error` so a `Completed` row never silently looks like a
    /// complete extraction; `None` after a complete extraction.
    #[serde(default)]
    pub extract_error: Option<String>,
    /// True once the archive auto-extraction step has finished (success, skipped entries, or
    /// failure) and that outcome is on disk (RB-15). A crash after extraction but before the
    /// final `Completed` persist must not re-run extraction into a duplicate `<name> (1)`
    /// folder on the next start.
    #[serde(default)]
    pub post_extract_done: bool,
}

impl DownloadItem {
    pub fn progress_fraction(&self) -> Option<f32> {
        let total = self.total_bytes?;
        if total == 0 {
            return Some(
                if matches!(
                    self.status,
                    DownloadStatus::Finalizing | DownloadStatus::Completed
                ) {
                    1.0
                } else {
                    0.0
                },
            );
        }
        Some((self.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AddDownloadRequest {
    pub url: String,
    pub filename: Option<String>,
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
    pub cookies: Option<String>,
    pub target_dir: Option<PathBuf>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub force_duplicate: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EngineSnapshot {
    /// Download rows shared copy-on-write with the engine. Cloning a snapshot is O(1): the UI,
    /// the tray monitor and `build_snapshot` all clone this `Arc` instead of the whole list.
    /// Rows are individually `Arc`-shared (LG-005), so copying the deque spine during a
    /// 20 Hz progress sample bumps refcounts only; solely an actively-updated row is
    /// cloned in full. Newest rows sit at the front; `VecDeque` keeps insertion at index 0 O(1).
    pub items: Arc<VecDeque<Arc<DownloadItem>>>,
    pub total_speed_bps: u64,
    pub active_count: usize,
    /// `(id, speed_bps)` of the active rows only (typically 0-6 entries), so UI smoothers can
    /// update the live rows without scanning the whole history at 20 Hz (P-09).
    pub active_speeds: Vec<(DownloadId, u64)>,
    /// Maximum `eta_secs` over active rows (None when no active row has an ETA), so MiniView
    /// can compare active ETA changes in O(1) instead of scanning the history for ETAs at 20 Hz.
    pub active_eta_max: Option<u64>,
    /// Number of tasks that are still running, including post-processing whose row was already
    /// removed. `active_count` counts rows by status, so a removed `Finalizing` row is invisible
    /// there; quit and power decisions must use this instead.
    pub running_tasks: usize,
    pub aggregate_progress: Option<f32>,
    pub speed_limit_bps: u64,
    pub all_paused: bool,
    pub has_error: bool,
    /// True when at least one row is `Completed` (cheap summary for the toolbar actions).
    pub has_completed: bool,
    /// True when at least one row waits in `Queued` (LG-008: O(1) for the UI instead of a
    /// fresh scan of every snapshot).
    pub has_queued: bool,
    /// True when the schedule window currently excludes new starts and at least one row is
    /// queued waiting for it (LG-011), plus the window's start hour for the row label.
    pub schedule_waiting: bool,
    pub schedule_start_hour: u8,
    /// Monotonic counter bumped when rows are inserted or removed and on every relink URL
    /// rewrite (the initial write and both rollbacks in `replace_url_and_cookies`), so
    /// consumers can skip rebuilding id sets while the membership and every row's canonical
    /// URL are unchanged.
    pub ids_revision: u64,
    /// Monotonic counter bumped on every change `RowIndexMap::build` depends on (row
    /// membership, row status, row filename), so the UI can cache the filtered row
    /// indices keyed by `(query, filter, content_revision)` instead of rescanning per frame.
    pub content_revision: u64,
    pub stats: PersistedStats,
}

/// A finished download whose post-processing had not ended when the state file was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPostProcessing {
    pub id: DownloadId,
    /// How often a later start already tried to finish it.
    pub resumes: u8,
    /// Target the entry was deferred for. Ids restart from `max+1` after a
    /// reload, so a reused id must not inherit another file's deferred
    /// post-processing; empty (legacy entries) matches by id only.
    #[serde(default)]
    pub target_path: PathBuf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedStats {
    pub total_bytes_downloaded: u64,
    pub total_completed_count: u64,
    pub peak_speed_bps: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(cookies: Option<&str>) -> DownloadItem {
        DownloadItem {
            id: DownloadId(1),
            url: "https://example.com/a.bin".to_string(),
            filename: "a.bin".to_string(),
            target_path: PathBuf::from("C:/dl/a.bin"),
            part_path: PathBuf::from("C:/dl/a.bin.leanget.part"),
            meta_path: PathBuf::from("C:/dl/a.bin.leanget.meta"),
            status: DownloadStatus::Paused,
            total_bytes: Some(10),
            downloaded_bytes: 5,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: true,
            etag: None,
            last_modified: None,
            referrer: None,
            user_agent: None,
            cookies: cookies.map(str::to_string),
            had_cookies: cookies.is_some(),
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
        }
    }

    fn seg(index: u8, start: u64, end: u64, downloaded: u64) -> SegmentState {
        SegmentState {
            index,
            start,
            end,
            downloaded,
        }
    }

    fn meta_with(segments: Vec<SegmentState>, total: Option<u64>) -> PartMeta {
        PartMeta {
            url: "https://example.com/a.bin".to_string(),
            etag: None,
            last_modified: None,
            total_bytes: total,
            supports_ranges: true,
            segments,
        }
    }

    #[test]
    fn part_meta_partition_must_tile_total_without_gaps() {
        let valid = meta_with(vec![seg(0, 0, 49, 10), seg(1, 50, 99, 0)], Some(100));
        assert!(valid.segments_form_partition());
        // Gap, overlap, wrong total and over-claimed bytes all break the partition.
        assert!(
            !meta_with(vec![seg(0, 0, 49, 0), seg(1, 60, 99, 0)], Some(100))
                .segments_form_partition()
        );
        assert!(
            !meta_with(vec![seg(0, 0, 60, 0), seg(1, 50, 99, 0)], Some(100))
                .segments_form_partition()
        );
        assert!(
            !meta_with(vec![seg(0, 0, 49, 0), seg(1, 50, 99, 0)], Some(90))
                .segments_form_partition()
        );
        assert!(!meta_with(vec![seg(0, 0, 99, 101)], Some(100)).segments_form_partition());
        assert!(!meta_with(vec![], Some(100)).segments_form_partition());
        assert!(!meta_with(vec![seg(0, 0, 99, 0)], None).segments_form_partition());
    }

    // E12: session cookies are credentials and must never be written to state.toml.
    #[test]
    fn cookies_are_not_serialized() {
        let encoded =
            toml::to_string(&sample_item(Some("sid=SECRET-COOKIE-VALUE"))).expect("serialize");
        assert!(!encoded.contains("SECRET-COOKIE-VALUE"), "{encoded}");
        assert!(
            !encoded
                .lines()
                .any(|l| l.trim_start().starts_with("cookies =")),
            "{encoded}"
        );
    }

    // E12 control: non-secret fields still round-trip, and old state files that still carry a
    // `cookies` key keep loading.
    #[test]
    fn state_without_or_with_legacy_cookies_still_loads() {
        let item = sample_item(None);
        let encoded = toml::to_string(&item).expect("serialize");
        let decoded: DownloadItem = toml::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, item);
        assert_eq!(decoded.cookies, None);

        let legacy = format!("{encoded}cookies = \"sid=old\"\n");
        let decoded: DownloadItem = toml::from_str(&legacy).expect("legacy deserialize");
        assert_eq!(decoded.cookies.as_deref(), Some("sid=old"));
    }
}

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DownloadId(pub u64);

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
    Failed { error: String },
}

impl DownloadStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Probing | Self::Downloading | Self::Finalizing)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed)
    }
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
    pub created_at_unix: u64,
    #[serde(default)]
    pub segment_progress: Vec<f32>,
    /// Optional expected SHA-256 hex digest (auto-verified upon completion when present).
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// Outcome of post-download automatic SHA-256 check (`Some(true)` = match, `Some(false)` = mismatch).
    #[serde(default)]
    pub sha256_verified: Option<bool>,
}

impl DownloadItem {
    pub fn progress_fraction(&self) -> Option<f32> {
        let total = self.total_bytes?;
        if total == 0 {
            return Some(if matches!(
                self.status,
                DownloadStatus::Finalizing | DownloadStatus::Completed
            ) {
                1.0
            } else {
                0.0
            });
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
    /// Newest rows sit at the front; `VecDeque` keeps insertion at index 0 O(1).
    pub items: Arc<VecDeque<DownloadItem>>,
    pub total_speed_bps: u64,
    pub active_count: usize,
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
    /// Monotonic counter bumped only when rows are inserted or removed, so consumers can skip
    /// rebuilding id sets while the membership is unchanged.
    pub ids_revision: u64,
    pub stats: PersistedStats,
}

/// A finished download whose post-processing had not ended when the state file was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPostProcessing {
    pub id: DownloadId,
    /// How often a later start already tried to finish it.
    pub resumes: u8,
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
            created_at_unix: 0,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
        }
    }

    // E12: session cookies are credentials and must never be written to state.toml.
    #[test]
    fn cookies_are_not_serialized() {
        let encoded = toml::to_string(&sample_item(Some("sid=SECRET-COOKIE-VALUE")))
            .expect("serialize");
        assert!(!encoded.contains("SECRET-COOKIE-VALUE"), "{encoded}");
        assert!(
            !encoded.lines().any(|l| l.trim_start().starts_with("cookies =")),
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

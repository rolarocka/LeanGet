use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::FileExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use futures_util::StreamExt;
use reqwest::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, COOKIE, DATE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE, REFERER, RETRY_AFTER,
    USER_AGENT,
};
use reqwest::{Client, Proxy, Response, StatusCode};
use tar::Archive;
use tokio::sync::watch;
use tokio::task::JoinSet;
use url::Url;

use crate::config::{Config, PersistedState, ScheduleConfig, SiteRule};
use crate::core::filename::{
    category_subfolder_for, deduplicate_path_avoiding, meta_path_for, part_path_for,
    resolve_filename, sanitize_windows_filename,
};
use crate::core::hash::{compute_sha256_hex, extract_sha256_from_text};
use crate::core::log_redact::redact_log_text;
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot, PartMeta,
    PersistedStats, SegmentState,
};
use crate::core::throttle::GlobalThrottle;
use crate::core::update::{UpdateInfo, check_latest_release};
use crate::io::{atomic_fs, win32_shell, win32_window};

const MULTI_SEGMENT_MIN_BYTES: u64 = 64 * 1024;
const SNAPSHOT_INTERVAL_MS: u64 = 50; // 20 Hz max UI update rate
const WRITE_BUF_BYTES: usize = 256 * 1024; // 256 KiB write coalescing buffer
/// Minimum size of the stolen half when rebalancing an unfinished segment to an idle worker.
const MIN_SPLIT_HALF_BYTES: u64 = 512 * 1024;
const MAX_DYNAMIC_SEGMENTS: usize = 64;
const MAX_SEGMENT_RETRIES: u32 = 5;
const MAX_COOPERATIVE_RETRIES: u32 = 12;
const MIN_EOF_RETRY_BYTES: u64 = 64 * 1024;
/// Maximum time a body read may stall before the transfer is failed (resets on every read).
const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum time to wait for response headers before failing the attempt. Body reads keep using
/// [`READ_IDLE_TIMEOUT`]; this bound deliberately does not apply to the whole transfer.
const REQUEST_HEADER_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("unsupported URL scheme (only http/https supported)")]
    UnsupportedScheme,
    #[error("download {0:?} not found")]
    NotFound(DownloadId),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("unexpected HTTP status {0}")]
    HttpStatus(StatusCode),
    #[error("filesystem error: {0}")]
    Fs(#[from] atomic_fs::FsError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to build HTTP client: {0}")]
    ClientInit(reqwest::Error),
}

pub fn build_engine_runtime() -> Result<tokio::runtime::Runtime, std::io::Error> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("leanget-net")
        .enable_all()
        .build()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    Running,
    Pause,
    CancelRemove,
}

/// `(downloaded_bytes, current_segment_length)` per segment; length shrinks if its tail is stolen.
type SegmentCounterList = Arc<Mutex<Vec<(Arc<AtomicU64>, Arc<AtomicU64>)>>>;

struct ActiveControl {
    cancel_tx: watch::Sender<StopReason>,
    live_bytes: Arc<AtomicU64>,
    last_sample_bytes: u64,
    last_sample_at: Instant,
    smoothed_speed: f64,
    resume_after_stop: bool,
    /// Set by `cancel_remove(.., true)`: also delete the target if the task finishes anyway.
    delete_target_on_remove: bool,
    segment_counters: SegmentCounterList,
}

const HOST_BACKOFF_SECS: u64 = 120;
const HOST_CAP_LIMIT: usize = 64;

struct EngineState {
    items: Vec<DownloadItem>,
    next_id: u64,
    max_concurrent: usize,
    segments_per_download: u8,
    download_dir: PathBuf,
    organize_by_file_type: bool,
    auto_extract_zip: bool,
    recycle_archive_after_extract: bool,
    write_zone_identifier: bool,
    site_rules: Vec<SiteRule>,
    schedule: ScheduleConfig,
    stats: PersistedStats,
    active: HashMap<DownloadId, ActiveControl>,
    /// Queue-ordered priority IDs requested via `download_next` (started ahead of regular FIFO).
    priority_ids: Vec<DownloadId>,
}

pub struct DownloadEngine {
    runtime: tokio::runtime::Handle,
    client: RwLock<Client>,
    read_idle_timeout: Duration,
    header_timeout: Duration,
    throttle: Arc<GlobalThrottle>,
    host_caps: Arc<Mutex<HashMap<String, (u8, Instant)>>>,
    state_path: PathBuf,
    state: Mutex<EngineState>,
    /// Serializes state-file writes so an older snapshot can never land after a newer one.
    state_save_lock: Mutex<()>,
    snapshot_tx: watch::Sender<EngineSnapshot>,
    ticker_running: AtomicBool,
}

fn build_http_client(proxy_url: Option<&str>) -> Result<Client, EngineError> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // Body-read stalls are enforced per chunk via `self.read_idle_timeout` rather than
        // `reqwest::ClientBuilder::read_timeout`, which would also abort slow-first-byte
        // response headers.
        .tcp_nodelay(true)
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::limited(10));
    if let Some(raw) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = Proxy::all(raw).map_err(EngineError::ClientInit)?;
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(EngineError::ClientInit)
}

impl DownloadEngine {
    pub fn new(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
    ) -> Result<Arc<Self>, EngineError> {
        Self::new_with_read_timeout(runtime, config, persisted, state_path, READ_IDLE_TIMEOUT)
    }

    fn new_with_read_timeout(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
        read_idle_timeout: Duration,
    ) -> Result<Arc<Self>, EngineError> {
        Self::new_with_timeouts(
            runtime,
            config,
            persisted,
            state_path,
            read_idle_timeout,
            REQUEST_HEADER_TIMEOUT,
        )
    }

    fn new_with_timeouts(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
        read_idle_timeout: Duration,
        header_timeout: Duration,
    ) -> Result<Arc<Self>, EngineError> {
        let client = build_http_client(config.proxy_url.as_deref())?;

        let max_id = persisted.items.iter().map(|i| i.id.0).max().unwrap_or(0);
        let throttle = Arc::new(GlobalThrottle::new(config.global_speed_limit_bps));

        let initial_state = EngineState {
            items: persisted.items,
            next_id: max_id.saturating_add(1),
            max_concurrent: config.max_concurrent_downloads.clamp(1, 6),
            segments_per_download: config.segments_per_download.clamp(1, 8),
            download_dir: config.download_dir.clone(),
            organize_by_file_type: config.organize_by_file_type,
            auto_extract_zip: config.auto_extract_zip,
            recycle_archive_after_extract: config.recycle_archive_after_extract,
            write_zone_identifier: config.write_zone_identifier,
            site_rules: config.site_rules.clone(),
            schedule: config.schedule,
            stats: persisted.stats,
            active: HashMap::new(),
            priority_ids: Vec::new(),
        };

        let initial_snapshot = build_snapshot(&initial_state, throttle.limit_bps());
        let (snapshot_tx, _) = watch::channel(initial_snapshot);

        Ok(Arc::new(Self {
            runtime,
            client: RwLock::new(client),
            read_idle_timeout,
            header_timeout,
            throttle,
            host_caps: Arc::new(Mutex::new(HashMap::new())),
            state_path,
            state: Mutex::new(initial_state),
            state_save_lock: Mutex::new(()),
            snapshot_tx,
            ticker_running: AtomicBool::new(false),
        }))
    }

    fn http_client(&self) -> Client {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Rebuilds the underlying HTTP client with an optional proxy URL (`http://host:port`).
    pub fn set_proxy(&self, proxy_url: Option<&str>) -> Result<(), EngineError> {
        let next = build_http_client(proxy_url)?;
        if let Ok(mut guard) = self.client.write() {
            *guard = next;
        }
        Ok(())
    }

    pub fn set_auto_extract_zip(&self, enabled: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.auto_extract_zip = enabled;
        }
    }

    pub fn set_recycle_archive_after_extract(&self, enabled: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.recycle_archive_after_extract = enabled;
        }
    }

    pub fn set_write_zone_identifier(&self, enabled: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.write_zone_identifier = enabled;
        }
    }

    pub fn set_site_rules(&self, rules: Vec<SiteRule>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.site_rules = rules;
        }
    }

    pub fn set_schedule(self: &Arc<Self>, schedule: ScheduleConfig) {
        if let Ok(mut guard) = self.state.lock() {
            guard.schedule = schedule;
        }
        self.schedule_queue();
    }

    pub fn tick_schedule(self: &Arc<Self>) {
        self.schedule_queue();
    }

    pub async fn check_for_updates(&self) -> Result<UpdateInfo, String> {
        let client = self.http_client();
        check_latest_release(&client, env!("CARGO_PKG_VERSION")).await
    }

    /// Returns a completed item matching `url` whose destination file still exists on disk.
    pub fn find_existing_completed(&self, url: &str) -> Option<DownloadItem> {
        let normalized = Url::parse(url.trim()).ok()?.to_string();
        let guard = self.state.lock().ok()?;
        guard
            .items
            .iter()
            .find(|item| {
                matches!(item.status, DownloadStatus::Completed)
                    && item.url == normalized
                    && item.target_path.is_file()
            })
            .cloned()
    }

    /// Returns true when an active site rule asks to surface Mini-View for `url`.
    pub fn matching_rule_shows_mini(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url.trim()) else {
            return false;
        };
        let Ok(guard) = self.state.lock() else {
            return false;
        };
        matching_site_rule(&guard.site_rules, &parsed).is_some_and(|r| r.show_mini)
    }

    fn record_host_throttle(&self, url: &str, cap_segments: u8) {
        let Ok(parsed) = Url::parse(url) else {
            return;
        };
        let Some(host) = normalized_host(&parsed) else {
            return;
        };
        if let Ok(mut caps) = self.host_caps.lock() {
            let now = Instant::now();
            caps.retain(|_, (_, exp)| *exp > now);
            if caps.len() >= HOST_CAP_LIMIT {
                caps.clear();
            }
            caps.insert(
                host,
                (
                    cap_segments.clamp(1, 8),
                    now + Duration::from_secs(HOST_BACKOFF_SECS),
                ),
            );
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<EngineSnapshot> {
        self.snapshot_tx.subscribe()
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        self.snapshot_tx.borrow().clone()
    }

    pub fn set_speed_limit(&self, bytes_per_sec: u64) {
        self.throttle.set_limit_bps(bytes_per_sec);
        self.publish_snapshot();
    }

    pub fn set_organize_by_file_type(&self, enabled: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.organize_by_file_type = enabled;
        }
    }

    pub fn update_settings(
        self: &Arc<Self>,
        max_concurrent: usize,
        segments_per_download: u8,
        download_dir: PathBuf,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard.max_concurrent = max_concurrent.clamp(1, 6);
            guard.segments_per_download = segments_per_download.clamp(1, 8);
            if !download_dir.as_os_str().is_empty() {
                guard.download_dir = download_dir;
            }
        }
        self.schedule_queue();
    }

    pub fn add_download(
        self: &Arc<Self>,
        req: AddDownloadRequest,
    ) -> Result<DownloadId, EngineError> {
        let parsed =
            Url::parse(req.url.trim()).map_err(|e| EngineError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::UnsupportedScheme);
        }

        let id = {
            let mut guard = self.state.lock().map_err(|_| {
                EngineError::Io(std::io::Error::other("engine state mutex poisoned"))
            })?;
            let id = DownloadId(guard.next_id);
            guard.next_id = guard.next_id.saturating_add(1);

            let base_dir = req
                .target_dir
                .clone()
                .unwrap_or_else(|| guard.download_dir.clone());
            let initial_name = resolve_filename(None, parsed.as_str(), req.filename.as_deref());
            let matched_sub = if req.target_dir.is_none() {
                matching_site_rule(&guard.site_rules, &parsed)
                    .and_then(|r| r.subfolder.as_deref())
                    .map(sanitize_windows_filename)
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            let dir = if let Some(sub) = matched_sub {
                base_dir.join(sub)
            } else if guard.organize_by_file_type
                && let Some(sub) = category_subfolder_for(&initial_name)
            {
                base_dir.join(sub)
            } else {
                base_dir
            };
            let reserved: HashSet<String> = guard
                .items
                .iter()
                .map(|i| i.target_path.to_string_lossy().to_lowercase())
                .collect();
            let target_path = deduplicate_path_avoiding(&dir, &initial_name, &reserved);
            let filename = target_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(initial_name);
            let part_path = part_path_for(&target_path);
            let meta_path = meta_path_for(&target_path);

            let cookies = req.cookies.filter(|s| !s.trim().is_empty());
            let had_cookies = cookies.is_some();
            let expected_sha256 = req
                .expected_sha256
                .as_deref()
                .and_then(extract_sha256_from_text);

            let item = DownloadItem {
                id,
                url: parsed.to_string(),
                filename,
                target_path,
                part_path,
                meta_path,
                status: DownloadStatus::Queued,
                total_bytes: None,
                downloaded_bytes: 0,
                speed_bps: 0,
                eta_secs: None,
                supports_ranges: false,
                etag: None,
                last_modified: None,
                referrer: req.referrer.filter(|s| !s.trim().is_empty()),
                user_agent: req.user_agent.filter(|s| !s.trim().is_empty()),
                cookies,
                had_cookies,
                created_at_unix: unix_now(),
                segment_progress: Vec::new(),
                expected_sha256,
                sha256_verified: None,
            };

            guard.items.insert(0, item);
            id
        };

        self.persist_state();
        self.publish_snapshot();
        self.schedule_queue();
        Ok(id)
    }

    pub fn pause(self: &Arc<Self>, id: DownloadId) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if let Some(ctrl) = guard.active.get_mut(&id) {
                ctrl.resume_after_stop = false;
                let _ = ctrl.cancel_tx.send(StopReason::Pause);
            } else if let Some(item) = guard.items.iter_mut().find(|i| i.id == id)
                && matches!(item.status, DownloadStatus::Queued)
            {
                item.status = DownloadStatus::Paused;
                item.speed_bps = 0;
                item.eta_secs = None;
                changed = true;
            }
        }
        if changed {
            self.persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    pub fn resume(self: &Arc<Self>, id: DownloadId) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if let Some(ctrl) = guard.active.get_mut(&id) {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            } else if let Some(item) = guard.items.iter_mut().find(|i| i.id == id)
                && matches!(
                    item.status,
                    DownloadStatus::Paused | DownloadStatus::Failed { .. }
                )
            {
                item.status = DownloadStatus::Queued;
                item.speed_bps = 0;
                item.eta_secs = None;
                changed = true;
            }
        }
        if changed {
            self.persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    /// Immediately starts a queued, paused, or failed download, bypassing `max_concurrent`.
    pub fn start_now(self: &Arc<Self>, id: DownloadId) {
        let mut spawned = None;
        if let Ok(mut guard) = self.state.lock() {
            if let Some(ctrl) = guard.active.get_mut(&id) {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            } else if let Some(idx) = guard.items.iter().position(|i| i.id == id)
                && matches!(
                    guard.items[idx].status,
                    DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed { .. }
                )
            {
                guard.items[idx].speed_bps = 0;
                guard.items[idx].eta_secs = None;
                spawned = Some(Self::activate_item(&mut guard, &self.host_caps, idx));
            }
        }

        if let Some((item, segments, cancel_rx, live_bytes)) = spawned {
            self.persist_state();
            self.publish_snapshot();
            self.ensure_ticker();
            let engine = Arc::clone(self);
            self.runtime.spawn(async move {
                engine
                    .run_download_task(item, segments, cancel_rx, live_bytes)
                    .await;
            });
        }
    }

    /// Moves a queued, paused, or failed download to the front of the queue without exceeding
    /// `max_concurrent`.
    pub fn download_next(self: &Arc<Self>, id: DownloadId) -> bool {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock()
            && let Some(item) = guard.items.iter_mut().find(|i| i.id == id)
            && matches!(
                item.status,
                DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed { .. }
            )
        {
            item.status = DownloadStatus::Queued;
            item.speed_bps = 0;
            item.eta_secs = None;
            guard.priority_ids.retain(|&p| p != id);
            guard.priority_ids.insert(0, id);
            changed = true;
        }
        if changed {
            self.persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
        changed
    }

    /// Replaces the URL (and optionally cookies) on an inactive, non-completed download and
    /// re-queues it to resume against existing `.part`/`.meta` data.
    pub fn replace_url_and_cookies(
        self: &Arc<Self>,
        id: DownloadId,
        new_url: String,
        new_cookies: Option<String>,
    ) -> Result<(), EngineError> {
        let parsed =
            Url::parse(new_url.trim()).map_err(|e| EngineError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::UnsupportedScheme);
        }
        let next_url = parsed.to_string();
        let next_origin = parsed.origin();

        let meta_path = {
            let mut guard = self.state.lock().map_err(|_| EngineError::NotFound(id))?;
            if guard.active.contains_key(&id) {
                return Err(EngineError::InvalidUrl(
                    "pause the download before updating its URL".to_string(),
                ));
            }
            let Some(item) = guard.items.iter_mut().find(|i| i.id == id) else {
                return Err(EngineError::NotFound(id));
            };
            if item.status.is_terminal() {
                return Err(EngineError::InvalidUrl(
                    "completed downloads cannot change URL".to_string(),
                ));
            }
            let origin_changed = Url::parse(&item.url)
                .map(|old| old.origin() != next_origin)
                .unwrap_or(true);
            item.url = next_url.clone();
            // Cookies were collected for the old origin. Never carry them across an origin
            // change; a caller that has fresh cookies for the new origin may supply them below.
            if origin_changed {
                item.cookies = None;
            }
            if let Some(c) = new_cookies.filter(|s| !s.trim().is_empty()) {
                item.cookies = Some(c);
            }
            item.status = DownloadStatus::Queued;
            item.speed_bps = 0;
            item.eta_secs = None;
            item.had_cookies = item.cookies.is_some();
            item.meta_path.clone()
        };

        if let Some(mut meta) = load_part_meta(&meta_path) {
            meta.url = next_url;
            let _ = save_part_meta(&meta_path, &meta);
        }

        self.persist_state();
        self.publish_snapshot();
        self.schedule_queue();
        Ok(())
    }

    /// Replaces the URL on an inactive, non-completed download (e.g. an expired signed link) and
    /// queues it to resume against any existing `.part`/`.meta` data.
    pub fn update_url(self: &Arc<Self>, id: DownloadId, new_url: String) -> Result<(), EngineError> {
        self.replace_url_and_cookies(id, new_url, None)
    }

    /// Validates that a probed relink target supports byte-range resumption and matches the
    /// expected file size before resuming against existing partial data.
    fn validate_relink_probe(
        probe: &ProbeResult,
        expected_total_bytes: Option<u64>,
    ) -> Result<(), EngineError> {
        if !probe.supports_ranges {
            return Err(EngineError::InvalidUrl(
                "relink target does not support range requests".to_string(),
            ));
        }
        if let Some(expected) = expected_total_bytes
            && probe.total_bytes != Some(expected)
        {
            return Err(EngineError::InvalidUrl(format!(
                "relink target size mismatch (expected {expected} bytes, got {:?})",
                probe.total_bytes
            )));
        }
        Ok(())
    }

    pub fn pause_all(self: &Arc<Self>) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            for ctrl in guard.active.values_mut() {
                ctrl.resume_after_stop = false;
                let _ = ctrl.cancel_tx.send(StopReason::Pause);
            }
            for item in &mut guard.items {
                if matches!(item.status, DownloadStatus::Queued) {
                    item.status = DownloadStatus::Paused;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.persist_state();
            self.publish_snapshot();
        }
    }

    /// Re-queues every failed download so the user can retry them in one click.
    pub fn retry_failed(self: &Arc<Self>) -> usize {
        let mut count = 0usize;
        if let Ok(mut guard) = self.state.lock() {
            for item in &mut guard.items {
                if matches!(item.status, DownloadStatus::Failed { .. }) {
                    item.status = DownloadStatus::Queued;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    count += 1;
                }
            }
        }
        if count > 0 {
            self.persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
        count
    }

    pub fn resume_all(self: &Arc<Self>) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            for ctrl in guard.active.values_mut() {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            }
            for item in &mut guard.items {
                if matches!(
                    item.status,
                    DownloadStatus::Paused | DownloadStatus::Failed { .. }
                ) {
                    item.status = DownloadStatus::Queued;
                    changed = true;
                }
            }
        }
        if changed {
            self.persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    pub fn cancel_remove(self: &Arc<Self>, id: DownloadId, delete_completed_file: bool) {
        let (removed, was_active) = if let Ok(mut guard) = self.state.lock() {
            let was_active = if let Some(ctrl) = guard.active.get_mut(&id) {
                ctrl.resume_after_stop = false;
                ctrl.delete_target_on_remove = delete_completed_file;
                let _ = ctrl.cancel_tx.send(StopReason::CancelRemove);
                true
            } else {
                false
            };
            let removed = guard
                .items
                .iter()
                .position(|i| i.id == id)
                .map(|pos| guard.items.remove(pos));
            (removed, was_active)
        } else {
            (None, false)
        };

        if let Some(item) = removed {
            // Active tasks clean up `.part`/`.meta` after dropping `shared_file` to avoid sharing violations.
            if !was_active {
                let _ = fs::remove_file(&item.part_path);
                let _ = fs::remove_file(&item.meta_path);
                if delete_completed_file && item.status.is_terminal() {
                    let _ = fs::remove_file(&item.target_path);
                }
            }
            self.persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    pub fn clear_completed(self: &Arc<Self>) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            let before = guard.items.len();
            guard.items.retain(|item| !item.status.is_terminal());
            changed = guard.items.len() != before;
        }
        if changed {
            self.persist_state();
            self.publish_snapshot();
        }
    }

    fn activate_item(
        guard: &mut EngineState,
        host_caps: &Mutex<HashMap<String, (u8, Instant)>>,
        idx: usize,
    ) -> (DownloadItem, u8, watch::Receiver<StopReason>, Arc<AtomicU64>) {
        let mut segments = guard.segments_per_download;
        if let Ok(parsed) = Url::parse(&guard.items[idx].url) {
            if let Some(rule_cap) =
                matching_site_rule(&guard.site_rules, &parsed).and_then(|r| r.max_connections)
            {
                segments = segments.min(rule_cap.clamp(1, 8));
            }
            if let Some(host) = normalized_host(&parsed)
                && let Ok(caps) = host_caps.lock()
                && let Some(&(host_cap, exp)) = caps.get(&host)
                && exp > Instant::now()
            {
                segments = segments.min(host_cap.clamp(1, 8));
            }
        }
        let id = guard.items[idx].id;
        let initial_bytes = guard.items[idx].downloaded_bytes;
        let (cancel_tx, cancel_rx) = watch::channel(StopReason::Running);
        let live_bytes = Arc::new(AtomicU64::new(initial_bytes));
        guard.items[idx].status = DownloadStatus::Probing;
        guard.active.insert(
            id,
            ActiveControl {
                cancel_tx,
                live_bytes: Arc::clone(&live_bytes),
                last_sample_bytes: initial_bytes,
                last_sample_at: Instant::now(),
                smoothed_speed: 0.0,
                resume_after_stop: false,
                delete_target_on_remove: false,
                segment_counters: Arc::new(Mutex::new(Vec::new())),
            },
        );
        (guard.items[idx].clone(), segments, cancel_rx, live_bytes)
    }

    /// Schedules queued downloads up to `max_concurrent` and ensures the 20 Hz snapshot ticker runs.
    fn schedule_queue(self: &Arc<Self>) {
        let to_start: Vec<(DownloadItem, u8, watch::Receiver<StopReason>, Arc<AtomicU64>)> = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            if guard.schedule.enabled
                && guard.schedule.queue_only_in_window
                && !guard
                    .schedule
                    .is_active_at_hour(win32_window::current_local_hour())
            {
                return;
            }
            let max_concurrent = guard.max_concurrent;
            let mut started = Vec::new();
            let mut selected_indices: Vec<usize> = Vec::new();

            // Priority items requested via `download_next` go first, then oldest queued FIFO.
            let priority_snapshot = std::mem::take(&mut guard.priority_ids);
            let mut remaining_priority = Vec::new();
            for pid in priority_snapshot {
                if let Some(idx) = guard.items.iter().position(|i| i.id == pid)
                    && matches!(guard.items[idx].status, DownloadStatus::Queued)
                {
                    if guard.active.len() + selected_indices.len() < max_concurrent {
                        selected_indices.push(idx);
                    } else {
                        remaining_priority.push(pid);
                    }
                }
            }
            guard.priority_ids = remaining_priority;

            // Start oldest queued items next (items are inserted at index 0 for newest-first UI).
            let queued_indices: Vec<usize> = guard
                .items
                .iter()
                .enumerate()
                .rev()
                .filter_map(|(idx, item)| {
                    (matches!(item.status, DownloadStatus::Queued)
                        && !selected_indices.contains(&idx))
                    .then_some(idx)
                })
                .collect();

            for idx in selected_indices.into_iter().chain(queued_indices) {
                if guard.active.len() >= max_concurrent {
                    break;
                }
                started.push(Self::activate_item(&mut guard, &self.host_caps, idx));
            }
            started
        };

        if !to_start.is_empty() {
            self.publish_snapshot();
            self.ensure_ticker();
            for (item, segments, cancel_rx, live_bytes) in to_start {
                let engine = Arc::clone(self);
                self.runtime.spawn(async move {
                    engine
                        .run_download_task(item, segments, cancel_rx, live_bytes)
                        .await;
                });
            }
        }
    }

    fn ensure_ticker(self: &Arc<Self>) {
        if self
            .ticker_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let engine = Arc::clone(self);
            self.runtime.spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_millis(SNAPSHOT_INTERVAL_MS));
                loop {
                    interval.tick().await;
                    let still_active = engine.sample_active_progress();
                    engine.publish_snapshot();
                    if !still_active {
                        engine.ticker_running.store(false, Ordering::Release);
                        // Re-check once after clearing flag to avoid missing a concurrent start.
                        let has_active = engine
                            .state
                            .lock()
                            .map(|g| !g.active.is_empty())
                            .unwrap_or(false);
                        if !has_active
                            || engine
                                .ticker_running
                                .compare_exchange(
                                    false,
                                    true,
                                    Ordering::AcqRel,
                                    Ordering::Acquire,
                                )
                                .is_err()
                        {
                            break;
                        }
                    }
                }
            });
        }
    }

    fn sample_active_progress(&self) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };
        if guard.active.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut updates: Vec<(DownloadId, u64, u64, Vec<f32>)> = Vec::new();
        for (id, ctrl) in &mut guard.active {
            let current = ctrl.live_bytes.load(Ordering::Relaxed);
            let elapsed = now
                .saturating_duration_since(ctrl.last_sample_at)
                .as_secs_f64();
            if elapsed >= 0.04 {
                let delta = current.saturating_sub(ctrl.last_sample_bytes);
                let instant_bps = delta as f64 / elapsed;
                ctrl.smoothed_speed = if ctrl.smoothed_speed == 0.0 {
                    instant_bps
                } else {
                    ctrl.smoothed_speed * 0.7 + instant_bps * 0.3
                };
                ctrl.last_sample_bytes = current;
                ctrl.last_sample_at = now;
            }
            let seg_fracs = ctrl
                .segment_counters
                .lock()
                .map(|segs| {
                    segs.iter()
                        .map(|(c, len)| {
                            let total = len.load(Ordering::Relaxed);
                            if total == 0 {
                                1.0
                            } else {
                                (c.load(Ordering::Relaxed) as f64 / total as f64).clamp(0.0, 1.0)
                                    as f32
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            updates.push((*id, current, ctrl.smoothed_speed.max(0.0) as u64, seg_fracs));
        }

        let mut total_sample_speed = 0u64;
        for (id, downloaded, speed_bps, seg_fracs) in updates {
            total_sample_speed = total_sample_speed.saturating_add(speed_bps);
            if let Some(item) = guard.items.iter_mut().find(|i| i.id == id) {
                item.downloaded_bytes = downloaded;
                item.speed_bps = speed_bps;
                item.segment_progress = seg_fracs;
                item.eta_secs = item.total_bytes.and_then(|total| {
                    if speed_bps > 0 && total > downloaded {
                        Some((total - downloaded) / speed_bps)
                    } else if downloaded >= total {
                        Some(0)
                    } else {
                        None
                    }
                });
            }
        }
        guard.stats.peak_speed_bps = guard.stats.peak_speed_bps.max(total_sample_speed);
        true
    }

    async fn run_download_task(
        self: Arc<Self>,
        mut item: DownloadItem,
        max_segments: u8,
        cancel_rx: watch::Receiver<StopReason>,
        live_bytes: Arc<AtomicU64>,
    ) {
        let outcome = self
            .execute_download(&mut item, max_segments, &cancel_rx, &live_bytes)
            .await;

        let stop_reason = *cancel_rx.borrow();
        let is_removed =
            matches!(outcome, Err(TaskAbort::Removed)) || stop_reason == StopReason::CancelRemove;
        let finished_ok = outcome.is_ok();
        let delete_target;
        let should_persist = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            let removed_ctrl = guard.active.remove(&item.id);
            let resume_after_stop = removed_ctrl.as_ref().is_some_and(|c| c.resume_after_stop);
            delete_target = removed_ctrl
                .as_ref()
                .is_some_and(|c| c.delete_target_on_remove);

            if is_removed {
                guard.items.retain(|i| i.id != item.id);
            } else if let Some(entry) = guard.items.iter_mut().find(|i| i.id == item.id) {
                *entry = item.clone();
                match outcome {
                    Ok(()) => {
                        entry.status = DownloadStatus::Completed;
                        entry.speed_bps = 0;
                        entry.eta_secs = Some(0);
                        guard.stats.total_completed_count =
                            guard.stats.total_completed_count.saturating_add(1);
                        guard.stats.total_bytes_downloaded = guard
                            .stats
                            .total_bytes_downloaded
                            .saturating_add(item.downloaded_bytes);
                    }
                    Err(TaskAbort::Paused) if resume_after_stop => {
                        entry.status = DownloadStatus::Queued;
                        entry.speed_bps = 0;
                        entry.eta_secs = None;
                    }
                    Err(TaskAbort::Paused) => {
                        entry.status = DownloadStatus::Paused;
                        entry.speed_bps = 0;
                        entry.eta_secs = None;
                    }
                    Err(TaskAbort::Removed) => {}
                    Err(TaskAbort::Failed(msg)) => {
                        // reqwest errors can contain the full signed URL; never persist or show it
                        // unredacted.
                        entry.status = DownloadStatus::Failed {
                            error: redact_log_text(&msg),
                        };
                        entry.speed_bps = 0;
                        entry.eta_secs = None;
                    }
                }
            }
            true
        };

        if is_removed {
            let _ = fs::remove_file(&item.part_path);
            let _ = fs::remove_file(&item.meta_path);
            // The download finished in the instant before the removal was observed: honour the
            // caller's request to delete the finished file too.
            if finished_ok && delete_target {
                let _ = fs::remove_file(&item.target_path);
            }
        }

        if should_persist {
            self.persist_state();
        }
        self.publish_snapshot();
        self.schedule_queue();
    }

    async fn execute_download(
        &self,
        item: &mut DownloadItem,
        max_segments: u8,
        cancel_rx: &watch::Receiver<StopReason>,
        live_bytes: &Arc<AtomicU64>,
    ) -> Result<(), TaskAbort> {
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running => {}
        }

        let existing_meta = load_part_meta(&item.meta_path).filter(|m| {
            m.url == item.url && item.part_path.exists()
        });

        if item.had_cookies && item.cookies.is_none() {
            return Err(TaskAbort::Failed(
                "Login cookies expired - add the download again from the browser".to_string(),
            ));
        }

        let probe = self.probe_url(item, cancel_rx).await?;
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running => {}
        }

        // Update filename from Content-Disposition only if starting fresh (no existing .part).
        if existing_meta.is_none()
            && let Some(cd) = probe.content_disposition.as_deref()
        {
            let previous_part_path = item.part_path.clone();
            let previous_meta_path = item.meta_path.clone();
            let resolved = resolve_filename(Some(cd), &item.url, None);
            let sanitized = sanitize_windows_filename(&resolved);
            if sanitized != item.filename
                && let Some(parent) = item.target_path.parent().map(Path::to_path_buf)
            {
                // Snapshot reserved paths under the lock, run disk-probing deduplication outside
                // the mutex, then commit if the reservation is still free.
                let new_target = loop {
                    let reserved: HashSet<String> = match self.state.lock() {
                        Ok(guard) => guard
                            .items
                            .iter()
                            .filter(|i| i.id != item.id)
                            .map(|i| i.target_path.to_string_lossy().to_lowercase())
                            .collect(),
                        Err(_) => break None,
                    };
                    let candidate = deduplicate_path_avoiding(&parent, &sanitized, &reserved);
                    let candidate_key = candidate.to_string_lossy().to_lowercase();
                    match self.state.lock() {
                        Ok(mut guard) => {
                            let conflict = guard.items.iter().any(|i| {
                                i.id != item.id
                                    && i.target_path.to_string_lossy().to_lowercase()
                                        == candidate_key
                            });
                            if conflict {
                                continue;
                            }
                            let new_name = candidate
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| sanitized.clone());
                            if let Some(entry) = guard.items.iter_mut().find(|i| i.id == item.id) {
                                entry.filename = new_name;
                                entry.part_path = part_path_for(&candidate);
                                entry.meta_path = meta_path_for(&candidate);
                                entry.target_path = candidate.clone();
                            }
                            break Some(candidate);
                        }
                        Err(_) => break None,
                    }
                };
                if let Some(new_target) = new_target {
                    item.filename = new_target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or(sanitized);
                    item.part_path = part_path_for(&new_target);
                    item.meta_path = meta_path_for(&new_target);
                    item.target_path = new_target;
                    // A resolved name starts fresh (`existing_meta` is None), so any part/meta
                    // under the previous name is unrecoverable and must not linger on disk or
                    // inflate the deduplication reservation set.
                    if item.part_path != previous_part_path {
                        let _ = fs::remove_file(&previous_part_path);
                    }
                    if item.meta_path != previous_meta_path {
                        let _ = fs::remove_file(&previous_meta_path);
                    }
                }
            }
        }

        let mut meta = match existing_meta {
            Some(m)
                if validators_match(&m, &probe)
                    && Self::validate_relink_probe(&probe, m.total_bytes).is_ok() =>
            {
                m
            }
            Some(_) if is_html_interstitial(probe.content_type.as_deref(), &item.filename) => {
                return Err(TaskAbort::Failed(
                    "Server returned an HTML page instead of the file - partial data kept"
                        .to_string(),
                ));
            }
            _ => {
                // Fresh start or server file changed before resume.
                let _ = fs::remove_file(&item.part_path);
                let _ = fs::remove_file(&item.meta_path);
                let segments = build_segments(
                    probe.total_bytes,
                    probe.supports_ranges,
                    max_segments,
                );
                PartMeta {
                    url: item.url.clone(),
                    etag: probe.etag.clone(),
                    last_modified: probe.last_modified.clone(),
                    total_bytes: probe.total_bytes,
                    supports_ranges: probe.supports_ranges,
                    segments,
                }
            }
        };

        item.total_bytes = meta.total_bytes;
        item.supports_ranges = meta.supports_ranges;
        item.etag = meta.etag.clone();
        item.last_modified = meta.last_modified.clone();
        item.status = DownloadStatus::Downloading;

        let initial_downloaded: u64 = meta.segments.iter().map(|s| s.downloaded).sum();
        item.downloaded_bytes = initial_downloaded;
        live_bytes.store(initial_downloaded, Ordering::Relaxed);
        self.sync_item_metadata(item);

        if let Some(parent) = item.part_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| TaskAbort::Failed(e.to_string()))?;
        }

        if meta.supports_ranges && !meta.segments.is_empty() {
            let total_bytes = meta.total_bytes.unwrap_or(0);
            let file = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&item.part_path)
                .map_err(|e| TaskAbort::Failed(e.to_string()))?;
            file.set_len(total_bytes)
                .map_err(|e| TaskAbort::Failed(e.to_string()))?;
            let shared_file = Arc::new(file);

            if !save_part_meta(&item.meta_path, &meta) {
                return Err(TaskAbort::Failed(
                    "failed to write resume metadata (.leanget.meta)".to_string(),
                ));
            }

            let result = self
                .run_ranged_segments(
                    item,
                    &probe,
                    &mut meta,
                    RangedContext {
                        max_segments,
                        shared_file: Arc::clone(&shared_file),
                        cancel_rx: cancel_rx.clone(),
                        live_bytes: Arc::clone(live_bytes),
                    },
                )
                .await;
            drop(shared_file);

            match result {
                Ok(()) => {}
                Err(RangedOutcome::ServerRestarted(resp)) => {
                    if is_html_interstitial(
                        header_str(resp.headers(), CONTENT_TYPE).as_deref(),
                        &item.filename,
                    ) {
                        return Err(TaskAbort::Failed(
                            "Server returned an HTML page instead of the file - partial data kept"
                                .to_string(),
                        ));
                    }
                    // Server returned 200 OK instead of 206 Partial Content (If-Range mismatch).
                    let _ = fs::remove_file(&item.meta_path);
                    let _ = fs::remove_file(&item.part_path);
                    item.downloaded_bytes = 0;
                    // The file changed on the server: the old total no longer applies.
                    item.total_bytes = None;
                    live_bytes.store(0, Ordering::Relaxed);
                    self.run_single_stream_from_response(item, *resp, cancel_rx, live_bytes)
                        .await?;
                }
                Err(RangedOutcome::Abort {
                    abort: TaskAbort::Removed,
                    ..
                }) => {
                    let _ = fs::remove_file(&item.part_path);
                    let _ = fs::remove_file(&item.meta_path);
                    return Err(TaskAbort::Removed);
                }
                Err(RangedOutcome::Abort { abort, part_synced }) => {
                    if part_synced {
                        let _ = save_part_meta(&item.meta_path, &meta);
                        item.downloaded_bytes = meta.segments.iter().map(|s| s.downloaded).sum();
                    }
                    return Err(abort);
                }
            }
        } else {
            // Single-stream fallback (ranges unsupported or unknown total length).
            let _ = fs::remove_file(&item.meta_path);
            item.downloaded_bytes = 0;
            live_bytes.store(0, Ordering::Relaxed);
            let request = self
                .build_get_request_url(&probe.final_url, item)
                .header(ACCEPT_ENCODING, "identity");
            let resp = self.send_with_cancel(request, cancel_rx).await?;
            if !resp.status().is_success() {
                return Err(TaskAbort::Failed(format!("HTTP {}", resp.status())));
            }
            if item.total_bytes.is_none()
                && let Some(len) = resp.content_length()
            {
                item.total_bytes = Some(len);
                self.sync_item_metadata(item);
            }
            self.run_single_stream_from_response(item, resp, cancel_rx, live_bytes)
                .await?;
        }

        if *cancel_rx.borrow() == StopReason::CancelRemove {
            let _ = fs::remove_file(&item.part_path);
            let _ = fs::remove_file(&item.meta_path);
            return Err(TaskAbort::Removed);
        }

        // Atomic finalization: claim a free target name, rename `.part` over our own placeholder,
        // then remove `.meta`. A file that appeared at the target meanwhile is never replaced.
        self.claim_final_target(item)?;
        if let Err(e) = atomic_fs::rename_with_retry(&item.part_path, &item.target_path) {
            // The placeholder is the empty file `claim_final_target` just created.
            let _ = fs::remove_file(&item.target_path);
            let _ = fs::remove_file(Self::claim_marker_for(&item.target_path));
            return Err(TaskAbort::Failed(e.to_string()));
        }
        let _ = fs::remove_file(&item.meta_path);
        let _ = fs::remove_file(Self::claim_marker_for(&item.target_path));

        item.downloaded_bytes = live_bytes.load(Ordering::Relaxed);
        if item.total_bytes.is_none() {
            item.total_bytes = Some(item.downloaded_bytes);
        }

        // The target is already atomically in place. Persist completion before SHA-256/extraction
        // so a quit or crash during post-processing cannot make the next session re-download it.
        // `run_download_task` still increments the completion stats once when it observes `Ok(())`.
        item.status = DownloadStatus::Completed;
        self.sync_item_metadata(item);
        self.persist_state();

        let (write_motw, should_extract, recycle_archive) = self
            .state
            .lock()
            .map(|g| {
                (
                    g.write_zone_identifier,
                    g.auto_extract_zip,
                    g.recycle_archive_after_extract,
                )
            })
            .unwrap_or((true, false, false));

        if write_motw {
            atomic_fs::write_zone_identifier(
                &item.target_path,
                item.referrer.as_deref(),
                Some(&item.url),
            );
        }

        if let Some(expected) = item.expected_sha256.clone() {
            let verify_path = item.target_path.clone();
            if let Ok(Ok(actual)) =
                tokio::task::spawn_blocking(move || compute_sha256_hex(&verify_path)).await
            {
                item.sha256_verified = Some(actual.eq_ignore_ascii_case(&expected));
            }
        }

        if should_extract && is_supported_archive(&item.target_path) {
            let archive_path = item.target_path.clone();
            let _ = tokio::task::spawn_blocking(move || match extract_archive_safely(&archive_path) {
                Ok(true) if recycle_archive => {
                    if let Err(err) = win32_shell::recycle_file(&archive_path) {
                        eprintln!(
                            "[leanget] recycle after extract failed for {}: {}",
                            archive_path.display(),
                            redact_log_text(&err.to_string())
                        );
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!(
                        "[leanget] auto-extract skipped for {}: {}",
                        archive_path.display(),
                        redact_log_text(&err)
                    );
                }
            })
            .await;
        }
        Ok(())
    }

    fn reserved_target_names(&self, except: DownloadId) -> HashSet<String> {
        self.state
            .lock()
            .map(|g| {
                g.items
                    .iter()
                    .filter(|i| i.id != except)
                    .map(|i| i.target_path.to_string_lossy().to_lowercase())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Sidecar proving that a 0-byte target is LeanGet's own claim placeholder, not a foreign
    /// file that happened to be empty. Removed after a successful rename.
    fn claim_marker_for(target: &Path) -> PathBuf {
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string());
        target.with_file_name(format!("{name}.leanget.claim"))
    }

    /// Atomically claims a free final path by creating an empty placeholder with `create_new`.
    /// If the planned target already exists (a foreign file appeared), a deduplicated name is
    /// claimed instead and `item` is updated. The caller renames the `.part` over the placeholder.
    fn claim_final_target(&self, item: &mut DownloadItem) -> Result<(), TaskAbort> {
        let mut candidate = item.target_path.clone();
        for _ in 0..1000 {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(_) => {
                    if candidate != item.target_path {
                        item.filename = candidate
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| item.filename.clone());
                        item.target_path = candidate;
                    }
                    let marker = Self::claim_marker_for(&item.target_path);
                    if let Err(err) = fs::write(&marker, b"") {
                        let _ = fs::remove_file(&item.target_path);
                        return Err(TaskAbort::Failed(format!(
                            "failed to create finalization marker: {err}"
                        )));
                    }
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Only reuse a 0-byte target when our own marker proves it is a crash
                    // placeholder; a foreign empty file must be deduplicated instead.
                    if candidate == item.target_path
                        && Self::claim_marker_for(&candidate).is_file()
                        && fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() == 0)
                    {
                        return Ok(());
                    }
                    let name = candidate
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| item.filename.clone());
                    let dir = candidate
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default();
                    let reserved = self.reserved_target_names(item.id);
                    candidate = deduplicate_path_avoiding(&dir, &name, &reserved);
                }
                Err(e) => return Err(TaskAbort::Failed(e.to_string())),
            }
        }
        Err(TaskAbort::Failed(
            "could not find a free file name for the finished download".to_string(),
        ))
    }

    async fn run_ranged_segments(
        &self,
        item: &DownloadItem,
        probe: &ProbeResult,
        meta: &mut PartMeta,
        context: RangedContext,
    ) -> Result<(), RangedOutcome> {
        let RangedContext {
            max_segments,
            shared_file,
            cancel_rx,
            live_bytes,
        } = context;
        let work_segments: Vec<Arc<ActiveSegment>> = meta
            .segments
            .iter()
            .map(|s| {
                let len = s.total_len();
                Arc::new(ActiveSegment {
                    bounds: Mutex::new(SegmentBounds {
                        start: s.start,
                        pos: s.next_offset(),
                        end: s.end,
                    }),
                    downloaded: Arc::new(AtomicU64::new(s.downloaded)),
                    len: Arc::new(AtomicU64::new(len)),
                })
            })
            .collect();

        let ctrl_counters = self
            .state
            .lock()
            .ok()
            .and_then(|g| g.active.get(&item.id).map(|c| Arc::clone(&c.segment_counters)));

        if let Some(ref seg_list_arc) = ctrl_counters
            && let Ok(mut seg_list) = seg_list_arc.lock()
        {
            *seg_list = work_segments
                .iter()
                .map(|s| (Arc::clone(&s.downloaded), Arc::clone(&s.len)))
                .collect();
        }

        let work_table = Arc::new(Mutex::new(WorkTable {
            segments: work_segments,
            next_unclaimed: 0,
        }));

        let (restart_tx, mut restart_rx) = watch::channel(false);
        let validator = if_range_validator(meta, probe.date.as_deref());
        let expected_total = meta.total_bytes;
        let healthy_workers = Arc::new(AtomicUsize::new(0));
        let allow_retries = self.read_idle_timeout >= Duration::from_secs(5);
        let worker_count = {
            // Respect the cap computed by activate_item (site rule / host backoff). Existing
            // segment metadata may contain more segments; fewer workers simply process them
            // sequentially, so the server never sees more concurrent connections than allowed.
            let max_workers = usize::from(max_segments.max(1));
            let unfinished = meta.segments.iter().filter(|s| !s.is_complete()).count();
            unfinished.min(max_workers)
        };

        let mut join_set = JoinSet::new();
        for _ in 0..worker_count {
            let client = self.http_client();
            let redirect_url = probe.final_url.clone();
            let original_url = item.url.clone();
            let user_agent = item.user_agent.clone();
            let referrer = item.referrer.clone();
            let cookies = item.cookies.clone();
            let validator = validator.clone();
            let file = Arc::clone(&shared_file);
            let throttle = Arc::clone(&self.throttle);
            let host_caps_ref = Arc::clone(&self.host_caps);
            let read_idle_timeout = self.read_idle_timeout;
            let header_timeout = self.header_timeout;
            let total_live = Arc::clone(&live_bytes);
            let table = Arc::clone(&work_table);
            let counters = ctrl_counters.clone();
            let healthy = Arc::clone(&healthy_workers);
            let mut seg_cancel = cancel_rx.clone();
            let mut seg_restart = restart_rx.clone();
            let restart_signal = restart_tx.clone();

            join_set.spawn(async move {
                let mut use_original_url = false;
                loop {
                    let Some((seg, _, _)) = claim_or_steal_segment(&table, counters.as_ref())
                    else {
                        return Ok(());
                    };

                    let mut own_retries = 0u32;
                    let mut coop_retries = 0u32;
                    let mut consecutive_failures = 0u32;

                    while let Some((request_offset, end_offset)) = seg.current_range() {
                        let active_url = if use_original_url {
                            &original_url
                        } else {
                            &redirect_url
                        };

                        match *seg_cancel.borrow() {
                            StopReason::Pause => {
                                return Err(SegmentErr::Paused);
                            }
                            StopReason::CancelRemove => {
                                return Err(SegmentErr::Removed);
                            }
                            StopReason::Running => {}
                        }

                        let mut req = client.get(active_url);
                        if let Some(ref ua) = user_agent {
                            req = req.header(USER_AGENT, ua);
                        }
                        // Cookies belong to the original download URL. Referrers are reduced to
                        // their origin when the redirect target differs, so page tokens do not
                        // follow the request to another host.
                        let send_referer = referrer
                            .as_deref()
                            .and_then(|value| referer_for_request(value, active_url));
                        if let Some(ref referer) = send_referer {
                            req = req.header(REFERER, referer);
                        }
                        if same_origin(&original_url, active_url)
                            && let Some(ref c) = cookies
                        {
                            req = req.header(COOKIE, c);
                        }
                        req = req
                            .header(RANGE, format!("bytes={request_offset}-{end_offset}"))
                            .header(ACCEPT_ENCODING, "identity");
                        if let Some(ref val) = validator {
                            req = req.header(IF_RANGE, val);
                        }

                        enum AttemptFailure {
                            Fatal(SegmentErr),
                            Retry {
                                msg: String,
                                delay: Option<Duration>,
                            },
                        }

                        let attempt_outcome: Result<(), AttemptFailure> = async {
                            enum HeaderOutcome {
                                Stopped(StopReason),
                                TimedOut,
                                Response(Result<Response, reqwest::Error>),
                            }

                            let header_outcome = tokio::select! {
                                biased;
                                _ = seg_cancel.changed() => {
                                    HeaderOutcome::Stopped(*seg_cancel.borrow())
                                }
                                result = tokio::time::timeout(header_timeout, req.send()) => {
                                    match result {
                                        Ok(response) => HeaderOutcome::Response(response),
                                        Err(_) => HeaderOutcome::TimedOut,
                                    }
                                }
                            };
                            let resp = match header_outcome {
                                HeaderOutcome::Stopped(StopReason::Pause) => {
                                    return Err(AttemptFailure::Fatal(SegmentErr::Paused));
                                }
                                HeaderOutcome::Stopped(StopReason::CancelRemove) => {
                                    return Err(AttemptFailure::Fatal(SegmentErr::Removed));
                                }
                                HeaderOutcome::Stopped(StopReason::Running) => {
                                    return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                        "download stop state changed unexpectedly".to_string(),
                                    )));
                                }
                                HeaderOutcome::TimedOut => {
                                    return Err(AttemptFailure::Retry {
                                        msg: format!(
                                            "request header timeout after {}s",
                                            header_timeout.as_secs()
                                        ),
                                        delay: None,
                                    });
                                }
                                HeaderOutcome::Response(Ok(response)) => response,
                                HeaderOutcome::Response(Err(err)) => {
                                    return Err(AttemptFailure::Retry {
                                        msg: err.to_string(),
                                        delay: None,
                                    });
                                }
                            };

                            let status = resp.status();
                            if status == StatusCode::OK {
                                // Server ignored Range or If-Range failed: restart cleanly from byte 0.
                                let _ = restart_signal.send(true);
                                return Err(AttemptFailure::Fatal(
                                    SegmentErr::RestartWithResponse(Box::new(resp)),
                                ));
                            }
                            if !use_original_url
                                && redirect_url != original_url
                                && matches!(
                                    status,
                                    StatusCode::UNAUTHORIZED
                                        | StatusCode::FORBIDDEN
                                        | StatusCode::NOT_FOUND
                                        | StatusCode::GONE
                                )
                            {
                                use_original_url = true;
                                return Err(AttemptFailure::Retry {
                                    msg: format!("HTTP {status} on redirect target"),
                                    delay: Some(Duration::from_millis(100)),
                                });
                            }
                            if status != StatusCode::PARTIAL_CONTENT {
                                if is_retryable_status(status) {
                                    if matches!(
                                        status,
                                        StatusCode::TOO_MANY_REQUESTS
                                            | StatusCode::SERVICE_UNAVAILABLE
                                    ) && let Ok(parsed_host) = Url::parse(active_url)
                                        && let Some(h) = parsed_host.host_str()
                                    {
                                        let key = h.trim_start_matches("www.").to_ascii_lowercase();
                                        if let Ok(mut g) = host_caps_ref.lock() {
                                            let now = Instant::now();
                                            g.retain(|_, (_, exp)| *exp > now);
                                            if g.len() < HOST_CAP_LIMIT {
                                                g.insert(
                                                    key,
                                                    (1, now + Duration::from_secs(HOST_BACKOFF_SECS)),
                                                );
                                            }
                                        }
                                    }
                                    return Err(AttemptFailure::Retry {
                                        msg: format!("HTTP {status}"),
                                        delay: parse_retry_after(resp.headers()),
                                    });
                                }
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                    "HTTP {status}"
                                ))));
                            }
                            // A 206 that starts elsewhere would silently corrupt the file.
                            if let Some(start) = resp
                                .headers()
                                .get(CONTENT_RANGE)
                                .and_then(|v| v.to_str().ok())
                                .and_then(parse_content_range_start)
                                && start != request_offset
                            {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                    "server returned bytes starting at {start}, expected {request_offset}"
                                ))));
                            }
                            if let (Some(expected), Some(actual)) = (
                                expected_total,
                                resp.headers()
                                    .get(CONTENT_RANGE)
                                    .and_then(|v| v.to_str().ok())
                                    .and_then(parse_content_range_total),
                            ) && expected != actual
                            {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                    "server total changed while resuming: expected {expected}, got {actual}"
                                ))));
                            }

                            let mut stream = resp.bytes_stream();
                            let mut write_buf = Vec::with_capacity(WRITE_BUF_BYTES);
                            let mut seg_done = false;
                            let mut bytes_this_attempt = 0u64;
                            let mut healthy_guard: Option<HealthyGuard> = None;

                            loop {
                                tokio::select! {
                                    biased;
                                    _ = seg_cancel.changed() => {
                                        match *seg_cancel.borrow() {
                                            StopReason::Pause => {
                                                flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                                    .map_err(AttemptFailure::Fatal)?;
                                                return Err(AttemptFailure::Fatal(SegmentErr::Paused));
                                            }
                                            StopReason::CancelRemove => {
                                                return Err(AttemptFailure::Fatal(SegmentErr::Removed));
                                            }
                                            StopReason::Running => {}
                                        }
                                    }
                                    _ = seg_restart.changed() => {
                                        if *seg_restart.borrow() {
                                            return Err(AttemptFailure::Fatal(
                                                SegmentErr::SiblingRestarted,
                                            ));
                                        }
                                    }
                                    chunk_res = tokio::time::timeout(read_idle_timeout, stream.next()) => {
                                        let chunk_res = match chunk_res {
                                            Ok(value) => value,
                                            Err(_) => {
                                                // Commit the bytes received so far before retrying;
                                                // otherwise a trickling server makes no progress and
                                                // the same bytes are downloaded forever.
                                                flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                                    .map_err(AttemptFailure::Fatal)?;
                                                return Err(AttemptFailure::Retry {
                                                    msg: "read idle timeout".to_string(),
                                                    delay: None,
                                                });
                                            }
                                        };
                                        let Some(chunk_res) = chunk_res else {
                                            break;
                                        };
                                        let chunk = match chunk_res {
                                            Ok(c) => c,
                                            Err(e) => {
                                                flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                                    .map_err(AttemptFailure::Fatal)?;
                                                if bytes_this_attempt >= MIN_EOF_RETRY_BYTES {
                                                    return Err(AttemptFailure::Retry {
                                                        msg: e.to_string(),
                                                        delay: None,
                                                    });
                                                }
                                                return Err(AttemptFailure::Fatal(
                                                    SegmentErr::Failed(e.to_string()),
                                                ));
                                            }
                                        };
                                        if chunk.is_empty() {
                                            continue;
                                        }
                                        if healthy_guard.is_none() {
                                            healthy_guard = Some(HealthyGuard::enter(&healthy));
                                        }
                                        consecutive_failures = 0;

                                        let _ = throttle
                                            .acquire_unless(chunk.len(), stop_requested(&mut seg_cancel))
                                            .await;
                                        match *seg_cancel.borrow() {
                                            StopReason::Pause => {
                                                flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                                    .map_err(AttemptFailure::Fatal)?;
                                                return Err(AttemptFailure::Fatal(SegmentErr::Paused));
                                            }
                                            StopReason::CancelRemove => {
                                                return Err(AttemptFailure::Fatal(SegmentErr::Removed));
                                            }
                                            StopReason::Running => {}
                                        }

                                        let remaining_in_seg =
                                            seg.remaining().saturating_sub(write_buf.len() as u64);
                                        let to_copy = chunk.len().min(remaining_in_seg as usize);
                                        if to_copy > 0 {
                                            write_buf.extend_from_slice(&chunk[..to_copy]);
                                            bytes_this_attempt =
                                                bytes_this_attempt.saturating_add(to_copy as u64);
                                        }
                                        if write_buf.len() >= WRITE_BUF_BYTES
                                            || (write_buf.len() as u64) >= seg.remaining()
                                        {
                                            seg_done = flush_segment_buf(
                                                &file,
                                                &seg,
                                                &mut write_buf,
                                                &total_live,
                                            )
                                            .map_err(AttemptFailure::Fatal)?;
                                        }
                                        if seg_done {
                                            break;
                                        }
                                    }
                                }
                            }

                            if !seg_done {
                                seg_done =
                                    flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                        .map_err(AttemptFailure::Fatal)?;
                            }
                            if !seg_done {
                                // Only retry mid-transfer drops when real data arrived; short
                                // truncated responses fail promptly to avoid stalling siblings.
                                if bytes_this_attempt >= MIN_EOF_RETRY_BYTES {
                                    return Err(AttemptFailure::Retry {
                                        msg: "unexpected EOF in segment".to_string(),
                                        delay: None,
                                    });
                                }
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                    "unexpected EOF in segment".to_string(),
                                )));
                            }
                            Ok(())
                        }
                        .await;

                        match attempt_outcome {
                            Ok(()) => break,
                            Err(AttemptFailure::Fatal(err)) => return Err(err),
                            Err(AttemptFailure::Retry { msg, delay }) => {
                                if !allow_retries {
                                    return Err(SegmentErr::Failed(msg));
                                }
                                if healthy.load(Ordering::Acquire) > 0
                                    && coop_retries < MAX_COOPERATIVE_RETRIES
                                {
                                    coop_retries += 1;
                                } else if own_retries < MAX_SEGMENT_RETRIES {
                                    own_retries += 1;
                                } else {
                                    return Err(SegmentErr::Failed(msg));
                                }
                                consecutive_failures += 1;
                                let wait = delay.unwrap_or_else(|| {
                                    Duration::from_secs(u64::from(consecutive_failures.min(5)))
                                });
                                tokio::select! {
                                    biased;
                                    _ = seg_cancel.changed() => {
                                        match *seg_cancel.borrow() {
                                            StopReason::Pause => return Err(SegmentErr::Paused),
                                            StopReason::CancelRemove => return Err(SegmentErr::Removed),
                                            StopReason::Running => {}
                                        }
                                    }
                                    _ = seg_restart.changed() => {
                                        if *seg_restart.borrow() {
                                            return Err(SegmentErr::SiblingRestarted);
                                        }
                                    }
                                    _ = tokio::time::sleep(wait) => {}
                                }
                            }
                        }
                    }
                }
            });
        }

        // Periodically flush `.leanget.meta` while segments are running (skip immediate t=0 tick).
        let mut meta_interval = tokio::time::interval(Duration::from_secs(1));
        meta_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        meta_interval.tick().await;
        let mut first_error: Option<SegmentErr> = None;
        let mut restart_resp: Option<Response> = None;

        // WHY: `JoinSet::join_next()` is cancel-safe across `select!` branches (unlike `Vec::remove(0)`).
        loop {
            tokio::select! {
                _ = meta_interval.tick() => {
                    // WHY: snapshot the counters first, then make those bytes durable, and only
                    // then persist the meta: it must never claim bytes the disk may not hold.
                    sync_meta_from_work(&work_table, meta);
                    if sync_part_file(&shared_file).await {
                        let _ = save_part_meta(&item.meta_path, meta);
                    }
                }
                _ = restart_rx.changed() => {}
                res_opt = join_set.join_next() => {
                    let Some(res) = res_opt else {
                        break;
                    };
                    match res {
                        Ok(Ok(())) => {}
                        Ok(Err(SegmentErr::RestartWithResponse(resp))) => {
                            if restart_resp.is_none() {
                                restart_resp = Some(*resp);
                            }
                        }
                        Ok(Err(err)) => {
                            if first_error.is_none() {
                                if matches!(err, SegmentErr::Failed(_)) {
                                    // WHY: do not wait on stalled siblings once the download failed.
                                    let _ = restart_tx.send(true);
                                }
                                first_error = Some(err);
                            }
                        }
                        Err(join_err) => {
                            if first_error.is_none() {
                                let _ = restart_tx.send(true);
                                first_error = Some(SegmentErr::Failed(join_err.to_string()));
                            }
                        }
                    }
                }
            }
        }

        sync_meta_from_work(&work_table, meta);
        let part_synced = sync_part_file(&shared_file).await;

        if let Some(resp) = restart_resp {
            return Err(RangedOutcome::ServerRestarted(Box::new(resp)));
        }

        if let Some(err) = first_error {
            return Err(RangedOutcome::Abort {
                abort: map_segment_err(err, *cancel_rx.borrow()),
                part_synced,
            });
        }

        if !part_synced {
            return Err(RangedOutcome::Abort {
                abort: TaskAbort::Failed(
                    "failed to flush the downloaded data to disk".to_string(),
                ),
                part_synced: false,
            });
        }

        Ok(())
    }

    async fn run_single_stream_from_response(
        &self,
        item: &mut DownloadItem,
        resp: Response,
        cancel_rx: &watch::Receiver<StopReason>,
        live_bytes: &Arc<AtomicU64>,
    ) -> Result<(), TaskAbort> {
        if let Some(len) = resp.content_length() {
            item.total_bytes = Some(len);
            item.supports_ranges = false;
            self.sync_item_metadata(item);
        }

        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&item.part_path)
            .map_err(|e| TaskAbort::Failed(e.to_string()))?;

        let mut offset = 0u64;
        let mut stream = resp.bytes_stream();
        let mut cancel_watch = cancel_rx.clone();
        let mut write_buf = Vec::with_capacity(WRITE_BUF_BYTES);

        let flush_buf = |buf: &mut Vec<u8>, off: &mut u64| -> Result<(), TaskAbort> {
            if buf.is_empty() {
                return Ok(());
            }
            write_all_at(&file, buf, *off).map_err(|e| TaskAbort::Failed(e.to_string()))?;
            *off = off.saturating_add(buf.len() as u64);
            live_bytes.store(*off, Ordering::Relaxed);
            buf.clear();
            Ok(())
        };

        loop {
            tokio::select! {
                biased;
                _ = cancel_watch.changed() => {
                    match *cancel_watch.borrow() {
                        StopReason::Pause => {
                            flush_buf(&mut write_buf, &mut offset)?;
                            item.downloaded_bytes = offset;
                            return Err(TaskAbort::Paused);
                        }
                        StopReason::CancelRemove => {
                            drop(file);
                            let _ = fs::remove_file(&item.part_path);
                            return Err(TaskAbort::Removed);
                        }
                        StopReason::Running => {}
                    }
                }
                chunk_res = tokio::time::timeout(self.read_idle_timeout, stream.next()) => {
                    let Some(chunk_res) = chunk_res.map_err(|_| {
                        TaskAbort::Failed("read idle timeout".to_string())
                    })? else {
                        break;
                    };
                    let chunk = chunk_res.map_err(|e| TaskAbort::Failed(e.to_string()))?;
                    if chunk.is_empty() {
                        continue;
                    }
                    let _ = self
                        .throttle
                        .acquire_unless(chunk.len(), stop_requested(&mut cancel_watch))
                        .await;
                    match *cancel_watch.borrow() {
                        StopReason::Pause => {
                            flush_buf(&mut write_buf, &mut offset)?;
                            item.downloaded_bytes = offset;
                            return Err(TaskAbort::Paused);
                        }
                        StopReason::CancelRemove => {
                            drop(file);
                            let _ = fs::remove_file(&item.part_path);
                            return Err(TaskAbort::Removed);
                        }
                        StopReason::Running => {}
                    }
                    write_buf.extend_from_slice(&chunk);
                    if write_buf.len() >= WRITE_BUF_BYTES {
                        flush_buf(&mut write_buf, &mut offset)?;
                    }
                }
            }
        }

        flush_buf(&mut write_buf, &mut offset)?;
        item.downloaded_bytes = offset;
        if let Some(total) = item.total_bytes
            && offset != total
        {
            return Err(TaskAbort::Failed(format!(
                "incomplete download: received {offset} of {total} bytes"
            )));
        }
        // The final rename does not flush file contents. Sync the data first so a crash right
        // after completion cannot publish a truncated target (the ranged path does the same).
        match tokio::task::spawn_blocking(move || file.sync_data()).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                return Err(TaskAbort::Failed(format!(
                    "failed to flush download file: {err}"
                )));
            }
            Err(err) => {
                return Err(TaskAbort::Failed(format!(
                    "failed to flush download file: {err}"
                )));
            }
        }
        Ok(())
    }

    /// Sends a request while enforcing the header timeout and reacting to pause/removal. The
    /// body read timeout is applied later, per chunk, so slow but progressing downloads survive.
    async fn send_with_cancel(
        &self,
        request: reqwest::RequestBuilder,
        cancel_rx: &watch::Receiver<StopReason>,
    ) -> Result<Response, TaskAbort> {
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running => {}
        }

        let mut cancel = cancel_rx.clone();
        tokio::select! {
            biased;
            _ = cancel.changed() => match *cancel.borrow() {
                StopReason::Pause => Err(TaskAbort::Paused),
                StopReason::CancelRemove => Err(TaskAbort::Removed),
                StopReason::Running => Err(TaskAbort::Failed(
                    "download stop state changed unexpectedly".to_string(),
                )),
            },
            result = tokio::time::timeout(self.header_timeout, request.send()) => {
                match result {
                    Ok(Ok(response)) => Ok(response),
                    Ok(Err(err)) => Err(TaskAbort::Failed(err.to_string())),
                    Err(_) => Err(TaskAbort::Failed(format!(
                        "request header timeout after {}s",
                        self.header_timeout.as_secs()
                    ))),
                }
            }
        }
    }

    async fn probe_url(
        &self,
        item: &DownloadItem,
        cancel_rx: &watch::Receiver<StopReason>,
    ) -> Result<ProbeResult, TaskAbort> {
        let client = self.http_client();
        let head_req = self
            .attach_headers(client.head(&item.url), item, &item.url)
            .header(ACCEPT_ENCODING, "identity");
        let head_resp = self.send_with_cancel(head_req, cancel_rx).await?;

        if head_resp.status().is_success() {
            let final_url = head_resp.url().to_string();
            let headers = head_resp.headers();
            let cd = header_str(headers, CONTENT_DISPOSITION);
            let ct = header_str(headers, CONTENT_TYPE);
            let effective_name = resolve_filename(cd.as_deref(), &final_url, Some(&item.filename));
            let has_attachment = cd
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains("attachment"));
            if !has_attachment && is_html_interstitial(ct.as_deref(), &effective_name) {
                return Err(TaskAbort::Failed(
                    "Server returned a web page instead of a file (login or confirmation may be required)"
                        .to_string(),
                ));
            }
            let total_bytes = headers
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let supports_ranges = headers
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("bytes"))
                && total_bytes.is_some_and(|n| n >= MULTI_SEGMENT_MIN_BYTES);

            return Ok(ProbeResult {
                final_url,
                total_bytes,
                supports_ranges,
                etag: header_str(headers, ETAG),
                last_modified: header_str(headers, LAST_MODIFIED),
                date: header_str(headers, DATE),
                content_disposition: cd,
                content_type: ct,
            });
        }

        // Fallback to GET with Range: bytes=0-0 when HEAD is rejected for any reason (many
        // servers answer HEAD with 403/404/400 while serving GET); a failing GET reports its own
        // status as the final error.
        {
            let get_req = self
                .build_get_request(item)
                .header(RANGE, "bytes=0-0")
                .header(ACCEPT_ENCODING, "identity");
            let get_resp = self.send_with_cancel(get_req, cancel_rx).await?;
            let final_url = get_resp.url().to_string();
            let status = get_resp.status();
            let headers = get_resp.headers();
            if status == StatusCode::RANGE_NOT_SATISFIABLE {
                let total_from_range = headers
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range_total);
                if total_from_range == Some(0) {
                    return Ok(ProbeResult {
                        final_url,
                        total_bytes: Some(0),
                        supports_ranges: false,
                        etag: header_str(headers, ETAG),
                        last_modified: header_str(headers, LAST_MODIFIED),
                        date: header_str(headers, DATE),
                        content_disposition: header_str(headers, CONTENT_DISPOSITION),
                        content_type: header_str(headers, CONTENT_TYPE),
                    });
                }
                return Err(TaskAbort::Failed(format!("HTTP {status}")));
            }
            if !status.is_success() {
                if matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
                ) {
                    self.record_host_throttle(&final_url, 1);
                }
                return Err(TaskAbort::Failed(format!("HTTP {status}")));
            }
            let cd = header_str(headers, CONTENT_DISPOSITION);
            let ct = header_str(headers, CONTENT_TYPE);
            let effective_name = resolve_filename(cd.as_deref(), &final_url, Some(&item.filename));
            let has_attachment = cd
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains("attachment"));
            if !has_attachment && is_html_interstitial(ct.as_deref(), &effective_name) {
                return Err(TaskAbort::Failed(
                    "Server returned a web page instead of a file (login or confirmation may be required)"
                        .to_string(),
                ));
            }
            let total_from_range = headers
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total);
            let total_bytes = total_from_range.or_else(|| {
                if status == StatusCode::OK {
                    headers
                        .get(CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                } else {
                    None
                }
            });
            let supports_ranges = status == StatusCode::PARTIAL_CONTENT
                && total_bytes.is_some_and(|n| n >= MULTI_SEGMENT_MIN_BYTES);

            Ok(ProbeResult {
                final_url,
                total_bytes,
                supports_ranges,
                etag: header_str(headers, ETAG),
                last_modified: header_str(headers, LAST_MODIFIED),
                date: header_str(headers, DATE),
                content_disposition: cd,
                content_type: ct,
            })
        }
    }

    fn build_get_request(&self, item: &DownloadItem) -> reqwest::RequestBuilder {
        self.build_get_request_url(&item.url, item)
    }

    fn build_get_request_url(&self, url: &str, item: &DownloadItem) -> reqwest::RequestBuilder {
        let client = self.http_client();
        self.attach_headers(client.get(url), item, url)
    }

    fn attach_headers(
        &self,
        mut req: reqwest::RequestBuilder,
        item: &DownloadItem,
        request_url: &str,
    ) -> reqwest::RequestBuilder {
        if let Some(ref ua) = item.user_agent {
            req = req.header(USER_AGENT, ua);
        }
        if let Some(referer) = item
            .referrer
            .as_deref()
            .and_then(|value| referer_for_request(value, request_url))
        {
            req = req.header(REFERER, referer);
        }
        // The browser collected these cookies for the original download URL. A redirect to a
        // different origin must not receive them.
        if same_origin(&item.url, request_url)
            && let Some(ref cookies) = item.cookies
        {
            req = req.header(COOKIE, cookies);
        }
        req
    }

    fn sync_item_metadata(&self, item: &DownloadItem) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(entry) = guard.items.iter_mut().find(|i| i.id == item.id)
        {
            entry.filename = item.filename.clone();
            entry.target_path = item.target_path.clone();
            entry.part_path = item.part_path.clone();
            entry.meta_path = item.meta_path.clone();
            entry.total_bytes = item.total_bytes;
            entry.supports_ranges = item.supports_ranges;
            entry.etag = item.etag.clone();
            entry.last_modified = item.last_modified.clone();
            entry.status = item.status.clone();
            entry.downloaded_bytes = item.downloaded_bytes;
        }
        self.publish_snapshot();
    }

    fn publish_snapshot(&self) {
        let Ok(guard) = self.state.lock() else {
            return;
        };
        let snap = build_snapshot(&guard, self.throttle.limit_bps());
        self.snapshot_tx.send_replace(snap);
    }

    fn persist_state(&self) {
        // Hold the save lock across the clone and the write: a slower, older snapshot must never
        // be renamed over a newer one. The state mutex is only held for the clone, so other
        // engine operations are not blocked by the fsync/rename.
        let _save = self
            .state_save_lock
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let persisted = {
            let Ok(guard) = self.state.lock() else {
                return;
            };
            PersistedState {
                items: guard.items.clone(),
                stats: guard.stats,
            }
        };
        if let Err(err) = persisted.save_to(&self.state_path) {
            eprintln!(
                "[leanget] failed to persist download state: {}",
                redact_log_text(&err.to_string())
            );
        }
    }
}

#[derive(Debug, Clone)]
struct ProbeResult {
    final_url: String,
    total_bytes: Option<u64>,
    supports_ranges: bool,
    etag: Option<String>,
    last_modified: Option<String>,
    date: Option<String>,
    content_disposition: Option<String>,
    content_type: Option<String>,
}

fn is_html_interstitial(content_type: Option<&str>, filename: &str) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim();
    if !mime.eq_ignore_ascii_case("text/html")
        && !mime.eq_ignore_ascii_case("application/xhtml+xml")
    {
        return false;
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    !ext.eq_ignore_ascii_case("html")
        && !ext.eq_ignore_ascii_case("htm")
        && !ext.eq_ignore_ascii_case("xhtml")
}

enum TaskAbort {
    Paused,
    Removed,
    Failed(String),
}

enum RangedOutcome {
    ServerRestarted(Box<Response>),
    Abort {
        abort: TaskAbort,
        part_synced: bool,
    },
}

/// Execution state for one ranged download. Grouped to keep the worker signature readable and
/// avoid passing the file/cancel/total bundle individually.
struct RangedContext {
    max_segments: u8,
    shared_file: Arc<File>,
    cancel_rx: watch::Receiver<StopReason>,
    live_bytes: Arc<AtomicU64>,
}

enum SegmentErr {
    Paused,
    Removed,
    SiblingRestarted,
    RestartWithResponse(Box<Response>),
    Failed(String),
}

/// Resolves once a pause or removal has been requested (never if the sender is gone).
async fn stop_requested(rx: &mut watch::Receiver<StopReason>) {
    let res = rx.wait_for(|r| *r != StopReason::Running).await.map(|_| ());
    if res.is_err() {
        std::future::pending::<()>().await;
    }
}

fn map_segment_err(err: SegmentErr, stop: StopReason) -> TaskAbort {
    match err {
        SegmentErr::Paused => TaskAbort::Paused,
        SegmentErr::Removed => TaskAbort::Removed,
        // A user stop that raced the error wins: the meta is resumable either way.
        SegmentErr::Failed(_) if stop == StopReason::Pause => TaskAbort::Paused,
        SegmentErr::Failed(_) if stop == StopReason::CancelRemove => TaskAbort::Removed,
        SegmentErr::Failed(msg) => TaskAbort::Failed(msg),
        SegmentErr::SiblingRestarted | SegmentErr::RestartWithResponse(_) => {
            TaskAbort::Failed("unexpected segment restart".to_string())
        }
    }
}

fn build_snapshot(state: &EngineState, speed_limit_bps: u64) -> EngineSnapshot {
    let mut total_speed_bps = 0u64;
    let mut active_count = 0usize;
    let mut sum_downloaded = 0u64;
    let mut sum_total = 0u64;
    let mut any_paused = false;
    let mut any_running = false;
    let mut has_error = false;

    for item in &state.items {
        if item.status.is_active() {
            active_count += 1;
            any_running = true;
            total_speed_bps = total_speed_bps.saturating_add(item.speed_bps);
            if let Some(total) = item.total_bytes {
                sum_total = sum_total.saturating_add(total);
                sum_downloaded = sum_downloaded.saturating_add(item.downloaded_bytes.min(total));
            }
        } else if matches!(item.status, DownloadStatus::Paused) {
            any_paused = true;
        } else if matches!(item.status, DownloadStatus::Failed { .. }) {
            has_error = true;
        }
    }

    let aggregate_progress = if sum_total > 0 {
        Some((sum_downloaded as f64 / sum_total as f64).clamp(0.0, 1.0) as f32)
    } else {
        None
    };

    EngineSnapshot {
        items: state.items.clone(),
        total_speed_bps,
        active_count,
        aggregate_progress,
        speed_limit_bps,
        all_paused: !any_running && any_paused,
        has_error,
        stats: state.stats,
    }
}

fn build_segments(total_bytes: Option<u64>, supports_ranges: bool, max_segments: u8) -> Vec<SegmentState> {
    if !supports_ranges {
        return Vec::new();
    }
    let Some(total) = total_bytes else {
        return Vec::new();
    };
    if total == 0 {
        return Vec::new();
    }

    let count = (max_segments.clamp(1, 8) as u64).min(total).max(1);
    let chunk_size = total / count;
    let mut segments = Vec::with_capacity(count as usize);
    let mut start = 0u64;

    for idx in 0..count {
        let end = if idx + 1 == count {
            total - 1
        } else {
            start + chunk_size - 1
        };
        segments.push(SegmentState {
            index: idx as u8,
            start,
            end,
            downloaded: 0,
        });
        start = end + 1;
    }

    segments
}

fn is_strong_etag(etag: &str) -> bool {
    let bytes = etag.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'
}

/// Parses an IMF-fixdate / RFC 1123 timestamp (`Thu, 01 Jan 1970 00:00:00 GMT`) into a monotonic
/// comparable second count (`YYYYMMDDHHMMSS`-like packed integer is insufficient across months;
/// use days-since-epoch).
fn parse_imf_date_unix(raw: &str) -> Option<i64> {
    let (_, rest) = raw.trim().split_once(',')?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month: i64 = match parts[1] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    let hms: Vec<&str> = parts[3].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let hour: i64 = hms[0].parse().ok()?;
    let min: i64 = hms[1].parse().ok()?;
    let sec: i64 = hms[2].parse().ok()?;

    // Howard Hinnant's civil-from-days inverse for UTC unix seconds.
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Weak ETags (`W/`) are not valid in `If-Range`; fall back to a strong `Last-Modified`
/// validator when available (`Date` at least 1 second newer, or `Date` absent).
fn if_range_validator(meta: &PartMeta, response_date: Option<&str>) -> Option<String> {
    if let Some(etag) = meta.etag.as_deref()
        && is_strong_etag(etag)
    {
        return Some(etag.to_string());
    }
    let lm = meta.last_modified.as_deref()?;
    if let (Some(lm_ts), Some(date_ts)) = (
        parse_imf_date_unix(lm),
        response_date.and_then(parse_imf_date_unix),
    ) && date_ts.saturating_sub(lm_ts) < 1
    {
        return None;
    }
    Some(lm.to_string())
}

fn validators_match(meta: &PartMeta, probe: &ProbeResult) -> bool {
    // Only a validator that can actually be used for If-Range may authorize a resume. A weak
    // ETag is not a strong validator; if there is no strong ETag we fall back to Last-Modified.
    if meta.etag.as_deref().is_some_and(is_strong_etag) {
        return matches!(
            (&meta.etag, &probe.etag),
            (Some(a), Some(b)) if a == b && is_strong_etag(b)
        );
    }
    if let (Some(a), Some(b)) = (&meta.last_modified, &probe.last_modified) {
        return a == b;
    }
    false
}

/// True when both URLs share scheme, host and effective port. Used to keep browser cookies
/// scoped to the origin for which the extension collected them.
fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    a.origin() == b.origin()
}

/// Keeps the full referrer for same-origin requests. For cross-origin redirects only the origin
/// is forwarded, so a page URL containing tokens is not leaked to another host.
fn referer_for_request(referrer: &str, request_url: &str) -> Option<String> {
    let mut parsed = Url::parse(referrer).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    if same_origin(parsed.as_str(), request_url) {
        Some(parsed.to_string())
    } else {
        Some(parsed.origin().ascii_serialization())
    }
}

fn header_str(headers: &reqwest::header::HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_content_range_total(value: &str) -> Option<u64> {
    let (_, total_str) = value.rsplit_once('/')?;
    if total_str.trim() == "*" {
        return None;
    }
    total_str.trim().parse::<u64>().ok()
}

/// Returns the first byte offset of a `Content-Range: bytes <start>-<end>/<total>` value.
fn parse_content_range_start(value: &str) -> Option<u64> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, _) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    start.trim().parse::<u64>().ok()
}

fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "seek_write returned 0 bytes",
            ));
        }
        offset = offset.saturating_add(written as u64);
        buf = &buf[written..];
    }
    Ok(())
}

struct SegmentBounds {
    start: u64,
    pos: u64,
    /// Inclusive end byte offset.
    end: u64,
}

struct ActiveSegment {
    bounds: Mutex<SegmentBounds>,
    downloaded: Arc<AtomicU64>,
    len: Arc<AtomicU64>,
}

struct HealthyGuard(Arc<AtomicUsize>);

impl HealthyGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}

impl Drop for HealthyGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.clamp(1, 15)))
}

fn normalized_host(url: &Url) -> Option<String> {
    url.host_str()
        .map(|h| h.trim().trim_start_matches("www.").to_ascii_lowercase())
        .filter(|h| !h.is_empty())
}

fn matching_site_rule<'a>(rules: &'a [SiteRule], url: &Url) -> Option<&'a SiteRule> {
    let host = normalized_host(url)?;
    rules.iter().find(|r| {
        let pat = r.domain.trim().trim_start_matches("www.");
        !pat.is_empty()
            && (host.eq_ignore_ascii_case(pat)
                || (host.len() > pat.len()
                    && host.ends_with(pat)
                    && host.as_bytes()[host.len() - pat.len() - 1] == b'.'))
    })
}

fn is_supported_archive(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".zip")
        || name.ends_with(".tar.gz")
        || name.ends_with(".tgz")
        || name.ends_with(".tar")
}

/// Limits for automatic archive extraction. Downloaded archives are untrusted input, so the
/// extractor refuses decompression bombs instead of filling the disk: at most `max_entries`
/// entries and `max_total_bytes` of written file data per archive.
#[derive(Clone, Copy, Debug)]
struct ExtractLimits {
    max_entries: usize,
    max_total_bytes: u64,
}

const DEFAULT_EXTRACT_LIMITS: ExtractLimits = ExtractLimits {
    max_entries: 50_000,
    max_total_bytes: 16 * 1024 * 1024 * 1024,
};

fn archive_dest_root(archive_path: &Path) -> PathBuf {
    let lower = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = if let Some(stripped) = lower
        .strip_suffix(".tar.gz")
        .or_else(|| lower.strip_suffix(".TAR.GZ"))
    {
        stripped.to_string()
    } else {
        archive_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "extracted".to_string())
    };
    archive_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(stem)
}

fn safe_relative_archive_path(rel: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

/// Maps a validated relative archive path below `dest_root`, sanitizing every component for
/// Windows. Traversal is already blocked, but entry names can still be device names (`CON`,
/// `NUL`) or alternate-data-stream syntax (`name:stream`); passing those to `File::create`
/// would open a device or an NTFS stream instead of a file below the destination.
fn safe_archive_target(dest_root: &Path, rel: &Path) -> Option<PathBuf> {
    let clean = safe_relative_archive_path(rel)?;
    let mut out = dest_root.to_path_buf();
    let mut pushed = false;
    for comp in clean.components() {
        if let Component::Normal(part) = comp {
            out.push(sanitize_windows_filename(&part.to_string_lossy()));
            pushed = true;
        }
    }
    pushed.then_some(out)
}

/// Copies one archive entry into `writer`, aborting once the remaining extraction budget is
/// exhausted. Accounting uses bytes actually written, so a lying entry header cannot bypass it.
fn copy_entry_bounded<R: std::io::Read, W: std::io::Write>(
    reader: R,
    writer: &mut W,
    remaining: &mut u64,
    entry_name: &str,
) -> Result<(), String> {
    let mut limited = reader.take(remaining.saturating_add(1));
    let written = std::io::copy(&mut limited, writer).map_err(|e| e.to_string())?;
    if written > *remaining {
        return Err(format!(
            "archive entry '{entry_name}' exceeds the extraction size limit"
        ));
    }
    *remaining -= written;
    Ok(())
}

fn extract_tar_reader<R: std::io::Read>(
    reader: R,
    dest_root: &Path,
    limits: ExtractLimits,
) -> Result<(), String> {
    let mut archive = Archive::new(reader);
    let entries = archive.entries().map_err(|e| e.to_string())?;
    let mut entry_count = 0usize;
    let mut remaining = limits.max_total_bytes;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| e.to_string())?;
        entry_count = entry_count.saturating_add(1);
        if entry_count > limits.max_entries {
            return Err(format!(
                "archive has more than {} entries",
                limits.max_entries
            ));
        }
        let etype = entry.header().entry_type();
        if etype.is_symlink() || etype.is_hard_link() {
            continue;
        }
        let rel = entry
            .path()
            .map_err(|e| e.to_string())?
            .into_owned();
        let Some(out_path) = safe_archive_target(dest_root, &rel) else {
            continue;
        };
        if etype.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else if etype.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out_file = File::create(&out_path).map_err(|e| e.to_string())?;
            copy_entry_bounded(
                &mut entry,
                &mut out_file,
                &mut remaining,
                &rel.to_string_lossy(),
            )?;
        }
    }
    Ok(())
}

/// Extracts `.zip`, `.tar.gz`, `.tgz`, or `.tar` into `<stem>/`, rejecting traversal or link
/// entries and enforcing [`DEFAULT_EXTRACT_LIMITS`].
fn extract_archive_safely(archive_path: &Path) -> Result<bool, String> {
    extract_archive_with_limits(archive_path, DEFAULT_EXTRACT_LIMITS)
}

fn extract_archive_with_limits(
    archive_path: &Path,
    limits: ExtractLimits,
) -> Result<bool, String> {
    let lower = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let dest_root = archive_dest_root(archive_path);

    if lower.ends_with(".zip") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        if archive.len() > limits.max_entries {
            return Err(format!(
                "archive has {} entries; limit is {}",
                archive.len(),
                limits.max_entries
            ));
        }
        fs::create_dir_all(&dest_root).map_err(|e| e.to_string())?;
        let mut remaining = limits.max_total_bytes;

        for idx in 0..archive.len() {
            let mut entry = archive.by_index(idx).map_err(|e| e.to_string())?;
            if entry.is_symlink() {
                continue;
            }
            let Some(rel) = entry.enclosed_name() else {
                continue;
            };
            let Some(out_path) = safe_archive_target(&dest_root, &rel) else {
                continue;
            };
            if entry.is_dir() {
                fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out_file = File::create(&out_path).map_err(|e| e.to_string())?;
            copy_entry_bounded(
                &mut entry,
                &mut out_file,
                &mut remaining,
                &rel.to_string_lossy(),
            )?;
        }
        return Ok(true);
    }

    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        fs::create_dir_all(&dest_root).map_err(|e| e.to_string())?;
        extract_tar_reader(GzDecoder::new(file), &dest_root, limits)?;
        return Ok(true);
    }

    if lower.ends_with(".tar") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        fs::create_dir_all(&dest_root).map_err(|e| e.to_string())?;
        extract_tar_reader(file, &dest_root, limits)?;
        return Ok(true);
    }

    Ok(false)
}

impl ActiveSegment {
    fn current_range(&self) -> Option<(u64, u64)> {
        let b = self.bounds.lock().ok()?;
        (b.pos <= b.end).then_some((b.pos, b.end))
    }

    fn remaining(&self) -> u64 {
        self.bounds
            .lock()
            .map(|b| (b.end.saturating_add(1)).saturating_sub(b.pos))
            .unwrap_or(0)
    }
}

struct WorkTable {
    segments: Vec<Arc<ActiveSegment>>,
    next_unclaimed: usize,
}

fn claim_or_steal_segment(
    table: &Mutex<WorkTable>,
    counters: Option<&SegmentCounterList>,
) -> Option<(Arc<ActiveSegment>, u64, u64)> {
    let mut wt = table.lock().ok()?;
    while wt.next_unclaimed < wt.segments.len() {
        let seg = Arc::clone(&wt.segments[wt.next_unclaimed]);
        wt.next_unclaimed += 1;
        if let Ok(b) = seg.bounds.lock()
            && b.pos <= b.end
        {
            return Some((Arc::clone(&seg), b.pos, b.end));
        }
    }

    if wt.segments.len() >= MAX_DYNAMIC_SEGMENTS {
        return None;
    }

    // Rebalance by splitting the back half of whichever active segment has the most bytes left.
    let mut best_victim: Option<(usize, u64)> = None;
    for (idx, seg) in wt.segments.iter().enumerate() {
        let rem = seg.remaining();
        if rem >= MIN_SPLIT_HALF_BYTES * 2 && best_victim.is_none_or(|(_, r)| rem > r) {
            best_victim = Some((idx, rem));
        }
    }
    let (victim_idx, _) = best_victim?;
    let stolen = {
        let victim = &wt.segments[victim_idx];
        let mut vb = victim.bounds.lock().ok()?;
        let rem = (vb.end.saturating_add(1)).saturating_sub(vb.pos);
        if rem < MIN_SPLIT_HALF_BYTES * 2 {
            return None;
        }
        let mid = vb.pos + rem / 2;
        let old_end = vb.end;
        vb.end = mid - 1;
        let new_victim_len = mid.saturating_sub(vb.start);
        victim.len.store(new_victim_len, Ordering::Release);

        Arc::new(ActiveSegment {
            bounds: Mutex::new(SegmentBounds {
                start: mid,
                pos: mid,
                end: old_end,
            }),
            downloaded: Arc::new(AtomicU64::new(0)),
            len: Arc::new(AtomicU64::new(old_end.saturating_sub(mid).saturating_add(1))),
        })
    };

    wt.segments.push(Arc::clone(&stolen));
    wt.next_unclaimed = wt.segments.len();
    if let Some(seg_list_arc) = counters
        && let Ok(mut seg_list) = seg_list_arc.lock()
    {
        seg_list.push((Arc::clone(&stolen.downloaded), Arc::clone(&stolen.len)));
    }
    let b = stolen.bounds.lock().ok()?;
    Some((Arc::clone(&stolen), b.pos, b.end))
}

fn flush_segment_buf(
    file: &File,
    seg: &ActiveSegment,
    buf: &mut Vec<u8>,
    total_live: &AtomicU64,
) -> Result<bool, SegmentErr> {
    let mut b = seg
        .bounds
        .lock()
        .map_err(|_| SegmentErr::Failed("segment lock poisoned".to_string()))?;
    if !buf.is_empty() {
        let avail = (b.end.saturating_add(1)).saturating_sub(b.pos);
        let n = buf.len().min(avail as usize);
        if n > 0 {
            write_all_at(file, &buf[..n], b.pos)
                .map_err(|e| SegmentErr::Failed(e.to_string()))?;
            b.pos = b.pos.saturating_add(n as u64);
            seg.downloaded
                .store(b.pos.saturating_sub(b.start), Ordering::Relaxed);
            total_live.fetch_add(n as u64, Ordering::Relaxed);
        }
        buf.clear();
    }
    Ok(b.pos > b.end)
}

fn sync_meta_from_work(table: &Mutex<WorkTable>, meta: &mut PartMeta) {
    let Ok(wt) = table.lock() else {
        return;
    };
    let mut segments = Vec::with_capacity(wt.segments.len());
    for (idx, seg) in wt.segments.iter().enumerate() {
        if let Ok(b) = seg.bounds.lock() {
            segments.push(SegmentState {
                index: idx as u8,
                start: b.start,
                end: b.end,
                downloaded: b.pos.saturating_sub(b.start),
            });
        }
    }
    if !segments.is_empty() {
        meta.segments = segments;
    }
}

/// Flushes the part file to stable storage off the async threads. Returns `false` on failure.
async fn sync_part_file(file: &Arc<File>) -> bool {
    let file = Arc::clone(file);
    matches!(
        tokio::task::spawn_blocking(move || file.sync_data()).await,
        Ok(Ok(()))
    )
}

fn load_part_meta(path: &Path) -> Option<PartMeta> {
    let raw = fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Persists resume metadata. Failures are logged and reported to the caller via `false`.
fn save_part_meta(path: &Path, meta: &PartMeta) -> bool {
    let bytes = match serde_json::to_vec(meta) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("[leanget] failed to encode resume metadata: {err}");
            return false;
        }
    };
    match atomic_fs::write_atomic(path, &bytes) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("[leanget] failed to save resume metadata: {err}");
            false
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockServerConfig {
        body: Arc<Mutex<Vec<u8>>>,
        etag: Arc<Mutex<String>>,
        accept_ranges: bool,
        chunk_delay: Duration,
        range_requests: Arc<AtomicUsize>,
    }

    async fn spawn_mock_server(cfg: MockServerConfig) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let base_url = format!("http://{addr}/payload.bin");

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let cfg = cfg.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    let mut lines = req_text.lines();
                    let first_line = lines.next().unwrap_or("");
                    let method = first_line.split_whitespace().next().unwrap_or("GET");

                    let mut range_hdr: Option<String> = None;
                    let mut if_range_hdr: Option<String> = None;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("range") {
                                range_hdr = Some(v.trim().to_string());
                            } else if k.eq_ignore_ascii_case("if-range") {
                                if_range_hdr = Some(v.trim().to_string());
                            }
                        }
                    }

                    let body = cfg.body.lock().expect("body").clone();
                    let etag = cfg.etag.lock().expect("etag").clone();

                    if method.eq_ignore_ascii_case("HEAD") {
                        let accept = if cfg.accept_ranges {
                            "Accept-Ranges: bytes\r\n"
                        } else {
                            ""
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {}\r\n{}Connection: close\r\n\r\n",
                            body.len(),
                            etag,
                            accept
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
                    }

                    let if_range_ok = if_range_hdr.as_deref().is_none_or(|v| v == etag);

                    if cfg.accept_ranges
                        && if_range_ok
                        && let Some(range) = range_hdr
                        && let Some(spec) = range.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        cfg.range_requests.fetch_add(1, Ordering::Relaxed);
                        let end = end.min(body.len().saturating_sub(1));
                        let slice = &body[start..=end];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: {}\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            body.len(),
                            etag
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        for chunk in slice.chunks(8192) {
                            if !cfg.chunk_delay.is_zero() {
                                tokio::time::sleep(cfg.chunk_delay).await;
                            }
                            if stream.write_all(chunk).await.is_err() {
                                return;
                            }
                        }
                        return;
                    }

                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {}\r\nConnection: close\r\n\r\n",
                        body.len(),
                        etag
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });

        (base_url, handle)
    }

    async fn wait_for_status(
        rx: &mut watch::Receiver<EngineSnapshot>,
        id: DownloadId,
        pred: impl Fn(&DownloadStatus) -> bool,
    ) -> DownloadItem {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(item) = rx.borrow().items.iter().find(|i| i.id == id).cloned()
                && pred(&item.status)
            {
                return item;
            }
            assert!(Instant::now() < deadline, "timed out waiting for download status");
            let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
        }
    }

    fn test_config(dir: &Path) -> Config {
        Config {
            download_dir: dir.to_path_buf(),
            global_speed_limit_bps: 0,
            max_concurrent_downloads: 3,
            segments_per_download: 4,
            ..Config::default()
        }
    }

    #[tokio::test]
    async fn multi_segment_download_completes_and_cleans_meta() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_multi_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let payload: Vec<u8> = (0..180_000usize).map(|i| (i % 251) as u8).collect();
        let range_requests = Arc::new(AtomicUsize::new(0));
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::ZERO,
            range_requests: Arc::clone(&range_requests),
        })
        .await;

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let mut rx = engine.subscribe();

        let id = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add");

        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), payload);
        assert!(!done.part_path.exists());
        assert!(!done.meta_path.exists());
        assert!(range_requests.load(Ordering::Relaxed) >= 4);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pause_and_resume_with_if_range_match_completes() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_resume_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let payload: Vec<u8> = (0..160_000usize).map(|i| ((i * 7) % 256) as u8).collect();
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(12),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let mut rx = engine.subscribe();

        let id = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add");

        wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
        tokio::time::sleep(Duration::from_millis(35)).await;
        engine.pause(id);
        let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
        assert!(paused.part_path.exists());

        engine.resume(id);
        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), payload);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn if_range_mismatch_restarts_cleanly_from_200_ok() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_ifrange_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let old_payload = vec![0xAAu8; 140_000];
        let new_payload = vec![0x55u8; 90_000];
        let body_arc = Arc::new(Mutex::new(old_payload));
        let etag_arc = Arc::new(Mutex::new("\"v1\"".to_string()));

        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::clone(&body_arc),
            etag: Arc::clone(&etag_arc),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(12),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let mut rx = engine.subscribe();

        let id = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add");

        wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        engine.pause(id);
        wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;

        // Mutate server payload + ETag while paused -> If-Range must trigger clean 200 OK restart.
        *body_arc.lock().expect("lock body") = new_payload.clone();
        *etag_arc.lock().expect("lock etag") = "\"v2\"".to_string();

        engine.resume(id);
        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), new_payload);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn single_stream_fallback_when_ranges_unsupported() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_single_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let payload = vec![0x3Cu8; 100_000];
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload.clone())),
            etag: Arc::new(Mutex::new("\"s1\"".to_string())),
            accept_ranges: false,
            chunk_delay: Duration::ZERO,
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let mut rx = engine.subscribe();

        let id = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add");

        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), payload);
        assert!(!done.supports_ranges);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn content_disposition_rename_removes_stale_part_file() {
        let dir = fresh_dir("cd_cleanup");
        let body = payload(4096);
        let handler_body = body.clone();
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            let extra = "Content-Disposition: attachment; filename=\"after.bin\"\r\n";
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(handler_body.len(), extra))];
            }
            vec![
                Step::Write(head_ok(handler_body.len(), extra)),
                Step::Write(handler_body.clone()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = engine
            .add_download(AddDownloadRequest {
                url,
                filename: Some("before.bin".to_string()),
                ..Default::default()
            })
            .expect("add");

        let old_part = part_path_for(&dir.join("before.bin"));
        fs::write(&old_part, b"stale partial bytes").expect("stale part");

        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(done.filename, "after.bin");
        assert!(
            !old_part.exists(),
            "the stale .part under the pre-rename name must be removed"
        );
        assert_eq!(fs::read(&done.target_path).expect("target"), body);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pausing_a_single_stream_keeps_received_progress_visible() {
        let dir = fresh_dir("single_pause");
        let body = payload(1024 * 1024);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                // No Accept-Ranges: the engine must take the single-stream path.
                return vec![Step::Write(head_ok(body.len(), ""))];
            }
            let mut steps = vec![Step::Write(head_ok(body.len(), ""))];
            for chunk in body.chunks(32 * 1024) {
                steps.push(Step::Write(chunk.to_vec()));
                steps.push(Step::Sleep(Duration::from_millis(40)));
            }
            steps
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);

        // Wait until bytes are flowing, then pause mid-transfer.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let progressed = rx
                .borrow()
                .items
                .iter()
                .find(|i| i.id == id)
                .is_some_and(|i| i.downloaded_bytes > 0 && i.status.is_active());
            if progressed {
                break;
            }
            assert!(Instant::now() < deadline, "single-stream download never started");
            let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
        }
        engine.pause(id);
        let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
        assert!(
            paused.downloaded_bytes > 0,
            "paused single-stream must keep its received bytes, got {}",
            paused.downloaded_bytes
        );
        assert_eq!(
            paused.downloaded_bytes,
            fs::metadata(&paused.part_path).expect("part file").len(),
            "reported progress must match the bytes written to .part"
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn multi_segment_download_survives_meta_flush_over_1s() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_slow_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // 160 KiB across 4 segments (~40 KiB/seg -> 5 chunks of 8 KiB * 250ms = ~1.25s > 1s meta tick).
        let payload: Vec<u8> = (0..160_000usize).map(|i| ((i * 13) % 251) as u8).collect();
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload.clone())),
            etag: Arc::new(Mutex::new("\"slow1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(250),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let mut rx = engine.subscribe();

        let id = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add");

        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), payload);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn truncated_segment_eof_fails_instead_of_corrupting() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_eof_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let url = format!("http://{addr}/trunc.bin");
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("HEAD") {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                    } else {
                        // Claim 25000 bytes in Content-Length, but close after 100 bytes.
                        let resp = "HTTP/1.1 206 Partial Content\r\nContent-Length: 25000\r\nContent-Range: bytes 0-24999/100000\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.write_all(&[0xABu8; 100]).await;
                    }
                });
            }
        });

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let mut rx = engine.subscribe();

        let id = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add");

        let failed = wait_for_status(&mut rx, id, |s| {
            matches!(s, DownloadStatus::Failed { .. } | DownloadStatus::Completed)
        })
        .await;
        assert!(matches!(failed.status, DownloadStatus::Failed { .. }));

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn concurrent_same_filename_deduplicates_in_memory() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_dedup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");

        let id1 = engine
            .add_download(AddDownloadRequest {
                url: "https://127.0.0.1:1/same.zip".to_string(),
                filename: Some("same.zip".to_string()),
                ..Default::default()
            })
            .expect("add 1");
        let id2 = engine
            .add_download(AddDownloadRequest {
                url: "https://127.0.0.1:1/same.zip".to_string(),
                filename: Some("same.zip".to_string()),
                ..Default::default()
            })
            .expect("add 2");

        let snap = engine.snapshot();
        let p1 = &snap.items.iter().find(|i| i.id == id1).expect("i1").target_path;
        let p2 = &snap.items.iter().find(|i| i.id == id2).expect("i2").target_path;
        assert_ne!(p1, p2);

        engine.cancel_remove(id1, false);
        engine.cancel_remove(id2, false);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn start_now_bypasses_max_concurrent_limit() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_startnow_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let payload = vec![0x5Au8; 64 * 1024];
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload)),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(60),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;

        let mut cfg = test_config(&dir);
        cfg.max_concurrent_downloads = 1;
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let mut rx = engine.subscribe();

        let id1 = engine
            .add_download(AddDownloadRequest {
                url: url.clone(),
                filename: Some("first.bin".to_string()),
                ..Default::default()
            })
            .expect("add 1");
        let id2 = engine
            .add_download(AddDownloadRequest {
                url,
                filename: Some("second.bin".to_string()),
                ..Default::default()
            })
            .expect("add 2");

        let _ = wait_for_status(&mut rx, id1, |s| {
            matches!(s, DownloadStatus::Probing | DownloadStatus::Downloading)
        })
        .await;
        let snap_before = engine.snapshot();
        let item2_before = snap_before
            .items
            .iter()
            .find(|i| i.id == id2)
            .expect("item 2");
        assert!(matches!(item2_before.status, DownloadStatus::Queued));
        assert_eq!(snap_before.active_count, 1);

        engine.start_now(id2);

        let _ = wait_for_status(&mut rx, id2, |s| {
            matches!(
                s,
                DownloadStatus::Probing | DownloadStatus::Downloading | DownloadStatus::Completed
            )
        })
        .await;
        let snap_after = engine.snapshot();
        assert!(snap_after.active_count >= 2 || matches!(
            snap_after.items.iter().find(|i| i.id == id2).expect("item 2").status,
            DownloadStatus::Downloading | DownloadStatus::Completed
        ));

        engine.cancel_remove(id1, false);
        engine.cancel_remove(id2, false);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // ---------------------------------------------------------------------------------------
    // Scripted mock server used by the hardening regression tests below.
    // ---------------------------------------------------------------------------------------

    #[derive(Clone, Debug)]
    struct ParsedReq {
        method: String,
        headers: HashMap<String, String>,
    }

    impl ParsedReq {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }

        fn range(&self) -> Option<(usize, usize)> {
            let spec = self.header("range")?.strip_prefix("bytes=")?;
            let (s, e) = spec.split_once('-')?;
            Some((s.parse().ok()?, e.parse().ok()?))
        }
    }

    enum Step {
        Write(Vec<u8>),
        Sleep(Duration),
        Hang,
    }

    type Handler = Arc<dyn Fn(&ParsedReq) -> Vec<Step> + Send + Sync>;
    type ReqLog = Arc<Mutex<Vec<ParsedReq>>>;

    async fn spawn_script_server(
        handler: Handler,
    ) -> (String, ReqLog, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let log: ReqLog = Arc::new(Mutex::new(Vec::new()));
        let log_for_server = Arc::clone(&log);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                let log = Arc::clone(&log_for_server);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let mut lines = text.split("\r\n");
                    let method = lines
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let mut headers = HashMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let req = ParsedReq { method, headers };
                    log.lock().expect("log").push(req.clone());
                    for step in handler(&req) {
                        match step {
                            Step::Write(bytes) => {
                                if stream.write_all(&bytes).await.is_err() {
                                    return;
                                }
                            }
                            Step::Sleep(d) => tokio::time::sleep(d).await,
                            Step::Hang => tokio::time::sleep(Duration::from_secs(3600)).await,
                        }
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://{addr}/payload.bin"), log, handle)
    }

    fn head_ok(len: usize, extra: &str) -> Vec<u8> {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n{extra}Connection: close\r\n\r\n")
            .into_bytes()
    }

    fn partial_head(start: usize, end: usize, total: usize, extra: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\n{extra}Connection: close\r\n\r\n",
            end - start + 1
        )
        .into_bytes()
    }

    /// Honest range-capable server: HEAD advertises ranges, GET honours `Range`.
    fn ranged_handler(body: Vec<u8>, extra: &'static str) -> Handler {
        Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    body.len(),
                    &format!("Accept-Ranges: bytes\r\n{extra}"),
                ))];
            }
            match req.range() {
                Some((s, e)) => {
                    let e = e.min(body.len() - 1);
                    vec![
                        Step::Write(partial_head(s, e, body.len(), extra)),
                        Step::Write(body[s..=e].to_vec()),
                    ]
                }
                None => vec![
                    Step::Write(head_ok(body.len(), extra)),
                    Step::Write(body.clone()),
                ],
            }
        })
    }

    fn payload(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn fresh_dir(tag: &str) -> PathBuf {
        static DIR_SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("leanget_eng_{tag}_{}_{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn engine_for(dir: &Path, tweak: impl FnOnce(&mut Config)) -> Arc<DownloadEngine> {
        let mut cfg = test_config(dir);
        tweak(&mut cfg);
        DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine")
    }

    async fn wait_within(
        rx: &mut watch::Receiver<EngineSnapshot>,
        id: DownloadId,
        pred: impl Fn(&DownloadStatus) -> bool,
        secs: u64,
    ) -> Option<DownloadItem> {
        wait_for_item_within(rx, id, |item| pred(&item.status), secs).await
    }

    /// Waits for a snapshot whose item matches `pred`, not just its status. Completion is
    /// published before post-processing (SHA-256/extraction) for crash safety, so tests that
    /// assert on post-processing results must wait for the later snapshot that carries them.
    async fn wait_for_item_within(
        rx: &mut watch::Receiver<EngineSnapshot>,
        id: DownloadId,
        pred: impl Fn(&DownloadItem) -> bool,
        secs: u64,
    ) -> Option<DownloadItem> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(item) = rx.borrow().items.iter().find(|i| i.id == id).cloned()
                && pred(&item)
            {
                return Some(item);
            }
            if Instant::now() >= deadline {
                return None;
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), rx.changed()).await;
        }
    }

    fn is_failed(s: &DownloadStatus) -> bool {
        matches!(s, DownloadStatus::Failed { .. })
    }

    fn is_final(s: &DownloadStatus) -> bool {
        matches!(s, DownloadStatus::Failed { .. } | DownloadStatus::Completed)
    }

    fn add_url(engine: &Arc<DownloadEngine>, url: &str) -> DownloadId {
        engine
            .add_download(AddDownloadRequest {
                url: url.to_string(),
                ..Default::default()
            })
            .expect("add")
    }

    fn engine_with_header_timeout(
        dir: &Path,
        header_timeout: Duration,
    ) -> Arc<DownloadEngine> {
        let cfg = test_config(dir);
        DownloadEngine::new_with_timeouts(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
            READ_IDLE_TIMEOUT,
            header_timeout,
        )
        .expect("engine")
    }

    #[test]
    fn origin_policy_helpers_are_strict_and_origin_only_for_cross_origin_referrers() {
        assert!(same_origin("http://example.com/a", "http://example.com:80/b"));
        assert!(same_origin("https://example.com/a", "https://example.com/b"));
        assert!(!same_origin("http://example.com/a", "https://example.com/a"));
        assert!(!same_origin("http://example.com/a", "http://example.com:8080/a"));
        assert!(!same_origin("not a url", "http://example.com/a"));

        assert_eq!(
            referer_for_request(
                "https://example.com/page?token=SECRET",
                "https://example.com/file"
            ),
            Some("https://example.com/page?token=SECRET".to_string())
        );
        assert_eq!(
            referer_for_request(
                "https://example.com/page?token=SECRET",
                "https://cdn.example.net/file"
            ),
            Some("https://example.com".to_string())
        );
    }

    #[test]
    fn resume_requires_a_strong_validator() {
        let base_meta = PartMeta {
            url: "https://example.com/file.bin".to_string(),
            etag: None,
            last_modified: None,
            total_bytes: Some(1024),
            supports_ranges: true,
            segments: Vec::new(),
        };
        let probe = ProbeResult {
            final_url: "https://example.com/file.bin".to_string(),
            total_bytes: Some(1024),
            supports_ranges: true,
            etag: None,
            last_modified: None,
            date: None,
            content_disposition: None,
            content_type: None,
        };

        assert!(!validators_match(&base_meta, &probe));
        assert!(!validators_match(
            &PartMeta { etag: Some("W/\"v1\"".to_string()), ..base_meta.clone() },
            &ProbeResult { etag: Some("W/\"v1\"".to_string()), ..probe.clone() },
        ));
        assert!(validators_match(
            &PartMeta { etag: Some("\"v1\"".to_string()), ..base_meta.clone() },
            &ProbeResult { etag: Some("\"v1\"".to_string()), ..probe.clone() },
        ));
        assert!(validators_match(
            &PartMeta {
                etag: Some("W/\"v1\"".to_string()),
                last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
                ..base_meta.clone()
            },
            &ProbeResult {
                etag: Some("W/\"v1\"".to_string()),
                last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
                ..probe
            },
        ));
    }

    // LG-01: a redirect to another origin must not receive the original origin's cookies or a
    // full referrer containing page tokens.
    #[tokio::test]
    async fn cross_origin_redirect_does_not_forward_cookies_or_full_referrer() {
        let dir = fresh_dir("cookie_origin_cross");
        let body = payload(2048);
        let body_for_handler = body.clone();
        let (target_url, target_log, target_server) = spawn_script_server(Arc::new(move |req| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                vec![Step::Write(head_ok(body_for_handler.len(), ""))]
            } else {
                vec![
                    Step::Write(head_ok(body_for_handler.len(), "")),
                    Step::Write(body_for_handler.clone()),
                ]
            }
        }))
        .await;

        let location = target_url.clone();
        let (source_url, _source_log, source_server) =
            spawn_script_server(Arc::new(move |_req| {
                vec![Step::Write(
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .into_bytes(),
                )]
            }))
            .await;

        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = engine
            .add_download(AddDownloadRequest {
                url: source_url,
                cookies: Some("sid=SECRET".to_string()),
                referrer: Some("https://source.example/page?token=SECRET".to_string()),
                ..Default::default()
            })
            .expect("add");

        let done = wait_within(&mut rx, id, is_final, 10)
            .await
            .expect("redirect download final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&done.target_path).expect("read target"), body);

        let get = target_log
            .lock()
            .expect("target log")
            .iter()
            .find(|r| r.method.eq_ignore_ascii_case("GET"))
            .cloned()
            .expect("GET reached redirect target");
        assert_eq!(get.header("cookie"), None, "cookie leaked to redirect target");
        assert_eq!(
            get.header("referer"),
            Some("https://source.example"),
            "cross-origin referrer must be origin-only"
        );

        source_server.abort();
        target_server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // Control for LG-01: same-origin downloads still receive cookies and the full referrer.
    #[tokio::test]
    async fn same_origin_download_still_sends_cookies_and_referrer() {
        let dir = fresh_dir("cookie_origin_same");
        let body = payload(2048);
        let body_for_handler = body.clone();
        let (url, log, server) = spawn_script_server(Arc::new(move |req| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                vec![Step::Write(head_ok(body_for_handler.len(), ""))]
            } else {
                vec![
                    Step::Write(head_ok(body_for_handler.len(), "")),
                    Step::Write(body_for_handler.clone()),
                ]
            }
        }))
        .await;
        let referrer = format!("{url}?page=source&token=KEEP");
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = engine
            .add_download(AddDownloadRequest {
                url: url.clone(),
                cookies: Some("sid=SECRET".to_string()),
                referrer: Some(referrer.clone()),
                ..Default::default()
            })
            .expect("add");

        let done = wait_within(&mut rx, id, is_final, 10)
            .await
            .expect("same-origin download final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        let get = log
            .lock()
            .expect("log")
            .iter()
            .find(|r| r.method.eq_ignore_ascii_case("GET"))
            .cloned()
            .expect("GET");
        assert_eq!(get.header("cookie"), Some("sid=SECRET"));
        assert_eq!(get.header("referer"), Some(referrer.as_str()));

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // LG-02: a server that never sends headers must fail and release the active slot.
    #[tokio::test]
    async fn request_header_timeout_fails_and_releases_slot() {
        let dir = fresh_dir("header_timeout");
        let (url, _log, server) =
            spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        let engine = engine_with_header_timeout(&dir, Duration::from_millis(150));
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);

        let failed = wait_within(&mut rx, id, is_failed, 5)
            .await
            .expect("header timeout must fail the download");
        match failed.status {
            DownloadStatus::Failed { error } => {
                assert!(error.contains("header timeout"), "{error}");
            }
            other => panic!("unexpected status: {other:?}"),
        }
        assert_eq!(engine.snapshot().active_count, 0);
        assert!(
            engine.state.lock().expect("state").active.is_empty(),
            "timed-out task must release its active slot"
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // LG-02: pause/cancel must interrupt the header wait, not wait for the header timeout.
    #[tokio::test]
    async fn cancel_during_request_header_wait_releases_slot() {
        let dir = fresh_dir("header_cancel");
        let (url, _log, server) =
            spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        let engine = engine_with_header_timeout(&dir, Duration::from_secs(10));
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);

        wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Probing), 5)
            .await
            .expect("download probes");
        engine.cancel_remove(id, false);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let removed = !engine
                .state
                .lock()
                .expect("state")
                .active
                .contains_key(&id);
            if removed {
                break;
            }
            assert!(Instant::now() < deadline, "cancel did not release the header wait");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(engine.snapshot().items.iter().all(|item| item.id != id));

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn state_save_lock_prevents_older_snapshot_from_winning() {
        let dir = fresh_dir("state_save_lock");
        let engine = engine_for(&dir, |_| {});
        let path = dir.join("state.toml");
        let guard = engine.state_save_lock.lock().expect("hold save lock");

        let worker = Arc::clone(&engine);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            worker
                .state
                .lock()
                .expect("state")
                .stats
                .total_completed_count = 1;
            ready_tx.send(()).expect("signal");
            worker.persist_state();
        });

        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker reached persist");
        engine
            .state
            .lock()
            .expect("state")
            .stats
            .total_completed_count = 2;
        drop(guard);
        handle.join().expect("worker");

        let loaded = PersistedState::load_from(&path);
        assert_eq!(loaded.stats.total_completed_count, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    // E1: finalization must never silently replace a file that appeared at the target.
    #[tokio::test]
    async fn finalize_never_replaces_existing_target() {
        let dir = fresh_dir("e1");
        let body = payload(64 * 1024);
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(100),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let target = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .expect("item")
            .target_path
            .clone();
        // A foreign file shows up at the reserved target while the download is running.
        fs::write(&target, b"user file").expect("sentinel");

        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&target).expect("sentinel intact"), b"user file");
        assert_ne!(done.target_path, target);
        assert_eq!(fs::read(&done.target_path).expect("download"), body);
        assert!(!done.part_path.exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finalize_does_not_replace_an_empty_foreign_target() {
        let dir = fresh_dir("e1_empty");
        let body = payload(64 * 1024);
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(100),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let target = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .expect("item")
            .target_path
            .clone();
        // A foreign empty file must not be mistaken for LeanGet's crash placeholder.
        fs::write(&target, b"").expect("empty sentinel");

        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::metadata(&target).expect("sentinel exists").len(), 0);
        assert_ne!(done.target_path, target);
        assert_eq!(fs::read(&done.target_path).expect("download"), body);
        assert!(!DownloadEngine::claim_marker_for(&done.target_path).exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E2: concurrent Content-Disposition renames must reserve unique names atomically.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn content_disposition_renames_reserve_unique_targets() {
        let dir = fresh_dir("e2");
        let handler: Handler = Arc::new(|req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    10,
                    "Content-Disposition: attachment; filename=\"report.bin\"\r\n",
                ))];
            }
            vec![
                Step::Sleep(Duration::from_millis(500)),
                Step::Write(head_ok(10, "")),
                Step::Write(vec![7u8; 10]),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |c| c.max_concurrent_downloads = 6);
        let mut rx = engine.subscribe();
        let ids: Vec<DownloadId> = (0..6)
            .map(|i| {
                engine
                    .add_download(AddDownloadRequest {
                        url: url.clone(),
                        filename: Some(format!("f{i}.bin")),
                        ..Default::default()
                    })
                    .expect("add")
            })
            .collect();
        for id in &ids {
            wait_within(
                &mut rx,
                *id,
                |s| matches!(s, DownloadStatus::Downloading | DownloadStatus::Completed),
                10,
            )
            .await
            .expect("downloading");
        }
        let mut live: Vec<String> = engine
            .snapshot()
            .items
            .iter()
            .map(|i| i.target_path.to_string_lossy().to_lowercase())
            .collect();
        live.sort();
        live.dedup();
        assert_eq!(live.len(), 6, "targets collided while downloading: {live:?}");

        let mut finals = Vec::new();
        for id in &ids {
            let done = wait_within(&mut rx, *id, is_final, 10).await.expect("final");
            assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
            assert!(done.target_path.exists());
            finals.push(done.target_path.to_string_lossy().to_lowercase());
        }
        finals.sort();
        finals.dedup();
        assert_eq!(finals.len(), 6);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E3a: a stalled body must fail after the read-idle timeout instead of hanging forever.
    #[tokio::test]
    async fn stalled_body_fails_after_read_idle_timeout() {
        let dir = fresh_dir("e3a");
        let handler: Handler = Arc::new(|req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(5000, ""))];
            }
            vec![
                Step::Write(head_ok(5000, "")),
                Step::Write(vec![1u8; 100]),
                Step::Hang,
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let cfg = test_config(&dir);
        let engine = DownloadEngine::new_with_read_timeout(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
            Duration::from_millis(300),
        )
        .expect("engine");
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let failed = wait_within(&mut rx, id, is_final, 5).await;
        assert!(
            failed.is_some_and(|i| is_failed(&i.status)),
            "stalled download did not fail within the idle timeout"
        );
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E3b: the first non-pause segment failure must cancel stalled sibling segments.
    #[tokio::test]
    async fn segment_failure_cancels_stalled_siblings() {
        let dir = fresh_dir("e3b");
        let handler: Handler = Arc::new(|req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(100_000, "Accept-Ranges: bytes\r\n"))];
            }
            let (s, e) = req.range().unwrap_or((0, 99_999));
            if s == 0 {
                // Claims a full segment, delivers 100 bytes and closes: unexpected EOF.
                vec![
                    Step::Write(partial_head(0, 24_999, 100_000, "")),
                    Step::Write(vec![9u8; 100]),
                ]
            } else {
                vec![Step::Write(partial_head(s, e, 100_000, "")), Step::Hang]
            }
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let failed = wait_within(&mut rx, id, is_final, 5).await;
        assert!(
            failed.is_some_and(|i| is_failed(&i.status)),
            "stalled siblings were not cancelled after a segment failure"
        );
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E4: any non-success HEAD falls back to a ranged GET probe.
    #[tokio::test]
    async fn head_forbidden_falls_back_to_ranged_get_probe() {
        let dir = fresh_dir("e4");
        let body = payload(100_000);
        let inner = ranged_handler(body.clone(), "");
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                )];
            }
            inner(req)
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E4 control: when the GET probe fails too, the final error is surfaced.
    #[tokio::test]
    async fn head_and_get_probe_failure_reports_get_status() {
        let dir = fresh_dir("e4b");
        let handler: Handler = Arc::new(|req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                )];
            }
            vec![Step::Write(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        match done.status {
            DownloadStatus::Failed { error } => assert!(error.contains("404"), "{error}"),
            other => panic!("expected failure, got {other:?}"),
        }
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    async fn if_range_values(etag: Option<&'static str>, last_modified: Option<&'static str>) -> Vec<Option<String>> {
        let dir = fresh_dir("e6");
        let body = payload(100_000);
        let mut extra = String::new();
        if let Some(e) = etag {
            extra.push_str(&format!("ETag: {e}\r\n"));
        }
        if let Some(l) = last_modified {
            extra.push_str(&format!("Last-Modified: {l}\r\n"));
        }
        let extra: &'static str = Box::leak(extra.into_boxed_str());
        let (url, log, server) = spawn_script_server(ranged_handler(body.clone(), extra)).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
        let values = log
            .lock()
            .expect("log")
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case("GET"))
            .map(|r| r.header("if-range").map(str::to_string))
            .collect();
        server.abort();
        let _ = fs::remove_dir_all(&dir);
        values
    }

    // E6: weak ETags are not valid for If-Range; prefer Last-Modified, else no validator.
    #[tokio::test]
    async fn weak_etag_is_not_used_as_if_range() {
        let weak_only = if_range_values(Some("W/\"v1\""), None).await;
        assert!(!weak_only.is_empty());
        assert!(weak_only.iter().all(Option::is_none), "{weak_only:?}");

        let lm = "Wed, 21 Oct 2015 07:28:00 GMT";
        let weak_and_lm = if_range_values(Some("W/\"v1\""), Some(lm)).await;
        assert!(!weak_and_lm.is_empty());
        assert!(weak_and_lm.iter().all(|v| v.as_deref() == Some(lm)), "{weak_and_lm:?}");
    }

    // E6 control: a strong ETag still drives If-Range.
    #[tokio::test]
    async fn strong_etag_is_still_used_as_if_range() {
        let strong = if_range_values(Some("\"v1\""), None).await;
        assert!(!strong.is_empty());
        assert!(strong.iter().all(|v| v.as_deref() == Some("\"v1\"")), "{strong:?}");
    }

    // E7: pause must interrupt a throttle wait instead of waiting for the bucket to refill.
    #[tokio::test]
    async fn pause_interrupts_throttle_wait() {
        let dir = fresh_dir("e7");
        let (url, _log, server) =
            spawn_script_server(ranged_handler(payload(100_000), "ETag: \"v1\"\r\n")).await;
        let engine = engine_for(&dir, |c| c.global_speed_limit_bps = 500);
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading), 5)
            .await
            .expect("downloading");
        tokio::time::sleep(Duration::from_millis(600)).await;
        engine.pause(id);
        let paused = wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 3).await;
        assert!(paused.is_some(), "pause was not honoured while throttled");
        engine.cancel_remove(id, false);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E8: the single-stream GET must request identity encoding.
    #[tokio::test]
    async fn single_stream_get_requests_identity_encoding() {
        let dir = fresh_dir("e8a");
        let body = payload(5000);
        let body_for_handler = body.clone();
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body_for_handler.len(), ""))];
            }
            vec![
                Step::Write(head_ok(body_for_handler.len(), "")),
                Step::Write(body_for_handler.clone()),
            ]
        });
        let (url, log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
        let encodings: Vec<Option<String>> = log
            .lock()
            .expect("log")
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case("GET"))
            .map(|r| r.header("accept-encoding").map(str::to_string))
            .collect();
        assert!(!encodings.is_empty());
        assert!(
            encodings.iter().all(|e| e.as_deref() == Some("identity")),
            "{encodings:?}"
        );
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    fn chunked_get_handler(head_len: usize, body: Vec<u8>) -> Handler {
        Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(head_len, ""))];
            }
            let mut out =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                    .to_vec();
            out.extend_from_slice(format!("{:x}\r\n", body.len()).as_bytes());
            out.extend_from_slice(&body);
            out.extend_from_slice(b"\r\n0\r\n\r\n");
            vec![Step::Write(out)]
        })
    }

    // E8: a body shorter than the advertised total must not complete as a valid file.
    #[tokio::test]
    async fn single_stream_length_mismatch_fails() {
        let dir = fresh_dir("e8b");
        let (url, _log, server) =
            spawn_script_server(chunked_get_handler(1000, payload(800))).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(is_failed(&done.status), "{:?}", done.status);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E8 control: a chunked body matching the advertised total still completes.
    #[tokio::test]
    async fn single_stream_matching_length_completes() {
        let dir = fresh_dir("e8c");
        let body = payload(1000);
        let (url, _log, server) =
            spawn_script_server(chunked_get_handler(1000, body.clone())).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E9: a 206 whose Content-Range does not start at the requested offset must fail loudly.
    #[tokio::test]
    async fn content_range_start_mismatch_fails() {
        let dir = fresh_dir("e9a");
        let body = payload(100_000);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body.len(), "Accept-Ranges: bytes\r\n"))];
            }
            let (s, e) = req.range().unwrap_or((0, body.len() - 1));
            let len = e - s + 1;
            // Lies about the offset: always answers with the first `len` bytes.
            vec![
                Step::Write(partial_head(0, len - 1, body.len(), "")),
                Step::Write(body[..len].to_vec()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(is_failed(&done.status), "{:?}", done.status);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_range_start_parses_standard_forms() {
        assert_eq!(parse_content_range_start("bytes 100-199/1000"), Some(100));
        assert_eq!(parse_content_range_start("bytes 0-0/*"), Some(0));
        assert_eq!(parse_content_range_start("bytes */1000"), None);
        assert_eq!(parse_content_range_start("garbage"), None);
    }

    // E9: a pause requested while a segment error races in must not turn into Failed.
    #[test]
    fn pause_racing_segment_error_is_not_failed() {
        let failed = || SegmentErr::Failed("boom".to_string());
        assert!(matches!(
            map_segment_err(failed(), StopReason::Pause),
            TaskAbort::Paused
        ));
        assert!(matches!(
            map_segment_err(failed(), StopReason::CancelRemove),
            TaskAbort::Removed
        ));
        // Control: a genuine failure stays a failure.
        assert!(matches!(
            map_segment_err(failed(), StopReason::Running),
            TaskAbort::Failed(m) if m == "boom"
        ));
        assert!(matches!(
            map_segment_err(SegmentErr::Paused, StopReason::Running),
            TaskAbort::Paused
        ));
    }

    #[test]
    fn claim_or_steal_segment_splits_tail_without_overlap() {
        let seg0 = Arc::new(ActiveSegment {
            bounds: Mutex::new(SegmentBounds {
                start: 0,
                pos: 100,
                end: (4 * 1024 * 1024) - 1,
            }),
            downloaded: Arc::new(AtomicU64::new(100)),
            len: Arc::new(AtomicU64::new(4 * 1024 * 1024)),
        });
        let table = Mutex::new(WorkTable {
            segments: vec![Arc::clone(&seg0)],
            next_unclaimed: 1,
        });
        let counters: SegmentCounterList = Arc::new(Mutex::new(vec![(
            Arc::clone(&seg0.downloaded),
            Arc::clone(&seg0.len),
        )]));

        let stolen = claim_or_steal_segment(&table, Some(&counters)).expect("steal");
        let b0 = seg0.bounds.lock().expect("b0");
        assert_eq!(b0.end + 1, stolen.1, "disjoint boundary");
        assert_eq!(stolen.2, (4 * 1024 * 1024) - 1);
        assert_eq!(counters.lock().expect("counters").len(), 2);
    }

    #[test]
    fn safe_tar_gz_extraction_rejects_traversal_and_extracts_valid_files() {
        let dir = fresh_dir("tar_extract");
        let archive_path = dir.join("bundle.tar.gz");
        {
            let file = File::create(&archive_path).expect("create");
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(enc);
            let data = b"hello tar";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, "sub/hello.txt", &data[..])
                .expect("append valid");
            builder.finish().expect("finish");
        }

        assert!(extract_archive_safely(&archive_path).expect("extract"));
        assert_eq!(
            fs::read_to_string(dir.join("bundle").join("sub").join("hello.txt")).expect("read"),
            "hello tar"
        );
        assert!(safe_relative_archive_path(Path::new("../escape.txt")).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_entry_names_are_sanitized_below_the_destination() {
        let dest = Path::new(r"C:\downloads\bundle");
        for (raw, expected) in [
            ("CON", "_CON"),
            ("sub/NUL.txt", r"sub\_NUL.txt"),
            ("name:ads", "name_ads"),
            ("trailing. ", "trailing"),
            ("ok.txt", "ok.txt"),
        ] {
            let target = safe_archive_target(dest, Path::new(raw)).expect("safe target");
            let rel = target.strip_prefix(dest).expect("below destination");
            assert_eq!(rel.to_string_lossy(), expected, "entry {raw:?}");
        }
        assert!(safe_archive_target(dest, Path::new("../escape")).is_none());
        assert!(safe_archive_target(dest, Path::new(r"..\escape")).is_none());
    }

    fn write_test_zip(path: &Path, files: &[(&str, &[u8])], links: &[(&str, &str)]) {
        use std::io::Write as _;
        let file = File::create(path).expect("zip create");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in files {
            writer.start_file(*name, options).expect("zip entry");
            writer.write_all(data).expect("zip write");
        }
        for (name, target) in links {
            writer
                .add_symlink(*name, *target, options)
                .expect("zip symlink");
        }
        writer.finish().expect("zip finish");
    }

    #[test]
    fn zip_extraction_skips_links_sanitizes_names_and_enforces_limits() {
        let dir = fresh_dir("archive_limits");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(
            &zip_path,
            &[("a.txt", b"aaaa"), ("CON", b"device"), ("sub/NUL.txt", b"nul")],
            &[("link.txt", "a.txt")],
        );

        assert!(extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 10,
                max_total_bytes: 1024,
            }
        )
        .expect("control extraction"));
        let root = dir.join("bundle");
        assert_eq!(fs::read(root.join("a.txt")).expect("a.txt"), b"aaaa");
        assert_eq!(
            fs::read(root.join("_CON")).expect("sanitized device"),
            b"device"
        );
        assert_eq!(
            fs::read(root.join("sub").join("_NUL.txt")).expect("sanitized nul"),
            b"nul"
        );
        assert!(
            !root.join("link.txt").exists(),
            "zip symlink entries must be skipped"
        );

        let entry_limited = extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 1,
                max_total_bytes: 1024,
            },
        );
        assert!(entry_limited.is_err(), "entry cap must reject the archive");

        let _ = fs::remove_dir_all(&root);
        let size_limited = extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 10,
                max_total_bytes: 5,
            },
        );
        assert!(size_limited.is_err(), "size cap must reject the archive");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tar_extraction_enforces_the_size_limit() {
        let dir = fresh_dir("tar_limits");
        let mut builder = tar::Builder::new(Vec::new());
        let data = b"0123456789";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.txt", &data[..])
            .expect("append");
        let bytes = builder.into_inner().expect("finish tar");

        let dest = dir.join("out");
        fs::create_dir_all(&dest).expect("mkdir");
        assert!(
            extract_tar_reader(
                &bytes[..],
                &dest,
                ExtractLimits {
                    max_entries: 10,
                    max_total_bytes: 5,
                }
            )
            .is_err(),
            "size cap must reject the oversized tar entry"
        );

        let _ = fs::remove_dir_all(&dest);
        fs::create_dir_all(&dest).expect("mkdir");
        assert!(
            extract_tar_reader(
                &bytes[..],
                &dest,
                ExtractLimits {
                    max_entries: 10,
                    max_total_bytes: 1024,
                }
            )
            .is_ok(),
            "control extraction succeeds"
        );
        assert_eq!(fs::read(dest.join("big.txt")).expect("read"), data.to_vec());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_sha256_site_rule_and_duplicate_guard_work() {
        let dir = fresh_dir("site_rule_sha");
        let body = payload(2048);
        let tmp_hash_file = dir.join("hashref.bin");
        fs::write(&tmp_hash_file, &body).expect("seed");
        let want_sha = compute_sha256_hex(&tmp_hash_file).expect("hash");

        let (url, _log, server) = spawn_script_server(chunked_get_handler(body.len(), body)).await;
        let engine = engine_for(&dir, |cfg| {
            cfg.site_rules.push(SiteRule {
                domain: "127.0.0.1".into(),
                subfolder: Some("LocalHost".into()),
                max_connections: Some(2),
                show_mini: true,
            });
        });
        assert!(engine.matching_rule_shows_mini(&url));
        let mut rx = engine.subscribe();
        let id = engine
            .add_download(AddDownloadRequest {
                url: url.clone(),
                expected_sha256: Some(want_sha.clone()),
                ..Default::default()
            })
            .expect("add");
        let done = wait_for_item_within(
            &mut rx,
            id,
            |item| is_final(&item.status) && item.sha256_verified.is_some(),
            10,
        )
        .await
        .expect("final with sha result");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(done.sha256_verified, Some(true));
        assert!(done.target_path.to_string_lossy().contains("LocalHost"));
        assert!(engine.find_existing_completed(&url).is_some());
        assert!(engine.snapshot().stats.total_completed_count >= 1);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_relink_probe_requires_range_and_matching_size() {
        let ok_probe = ProbeResult {
            final_url: "https://cdn2.example.com/app.zip".into(),
            total_bytes: Some(1024),
            supports_ranges: true,
            etag: None,
            last_modified: None,
            date: None,
            content_disposition: None,
            content_type: None,
        };
        assert!(DownloadEngine::validate_relink_probe(&ok_probe, Some(1024)).is_ok());
        assert!(DownloadEngine::validate_relink_probe(&ok_probe, None).is_ok());
        assert!(DownloadEngine::validate_relink_probe(&ok_probe, Some(2048)).is_err());

        let no_range = ProbeResult {
            supports_ranges: false,
            ..ok_probe
        };
        assert!(DownloadEngine::validate_relink_probe(&no_range, Some(1024)).is_err());
    }
}

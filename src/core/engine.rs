use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use reqwest::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE,
    ETAG, IF_RANGE, LAST_MODIFIED, RANGE, REFERER, USER_AGENT,
};
use reqwest::{Client, Response, StatusCode};
use tokio::sync::watch;
use tokio::task::JoinSet;
use url::Url;

use crate::config::{Config, PersistedState};
use crate::core::filename::{
    category_subfolder_for, deduplicate_path_avoiding, meta_path_for, part_path_for,
    resolve_filename, sanitize_windows_filename,
};
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot, PartMeta,
    SegmentState,
};
use crate::core::throttle::GlobalThrottle;
use crate::io::atomic_fs;

const MULTI_SEGMENT_MIN_BYTES: u64 = 64 * 1024;
const SNAPSHOT_INTERVAL_MS: u64 = 50; // 20 Hz max UI update rate
const WRITE_BUF_BYTES: usize = 256 * 1024; // 256 KiB write coalescing buffer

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

type SegmentCounterList = Arc<Mutex<Vec<(Arc<AtomicU64>, u64)>>>;

struct ActiveControl {
    cancel_tx: watch::Sender<StopReason>,
    live_bytes: Arc<AtomicU64>,
    last_sample_bytes: u64,
    last_sample_at: Instant,
    smoothed_speed: f64,
    resume_after_stop: bool,
    segment_counters: SegmentCounterList,
}

struct EngineState {
    items: Vec<DownloadItem>,
    next_id: u64,
    max_concurrent: usize,
    segments_per_download: u8,
    download_dir: PathBuf,
    organize_by_file_type: bool,
    active: HashMap<DownloadId, ActiveControl>,
}

pub struct DownloadEngine {
    runtime: tokio::runtime::Handle,
    client: Client,
    throttle: Arc<GlobalThrottle>,
    state_path: PathBuf,
    state: Mutex<EngineState>,
    snapshot_tx: watch::Sender<EngineSnapshot>,
    ticker_running: AtomicBool,
}

impl DownloadEngine {
    pub fn new(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
    ) -> Result<Arc<Self>, EngineError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(EngineError::ClientInit)?;

        let max_id = persisted.items.iter().map(|i| i.id.0).max().unwrap_or(0);
        let throttle = Arc::new(GlobalThrottle::new(config.global_speed_limit_bps));

        let initial_state = EngineState {
            items: persisted.items,
            next_id: max_id.saturating_add(1),
            max_concurrent: config.max_concurrent_downloads.clamp(1, 6),
            segments_per_download: config.segments_per_download.clamp(1, 8),
            download_dir: config.download_dir.clone(),
            organize_by_file_type: config.organize_by_file_type,
            active: HashMap::new(),
        };

        let initial_snapshot = build_snapshot(&initial_state, throttle.limit_bps());
        let (snapshot_tx, _) = watch::channel(initial_snapshot);

        Ok(Arc::new(Self {
            runtime,
            client,
            throttle,
            state_path,
            state: Mutex::new(initial_state),
            snapshot_tx,
            ticker_running: AtomicBool::new(false),
        }))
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
            let dir = if guard.organize_by_file_type
                && let Some(sub) = category_subfolder_for(&initial_name)
            {
                base_dir.join(sub)
            } else {
                base_dir
            };
            let reserved: HashSet<String> = guard
                .items
                .iter()
                .map(|i| i.target_path.to_string_lossy().to_ascii_lowercase())
                .collect();
            let target_path = deduplicate_path_avoiding(&dir, &initial_name, &reserved);
            let filename = target_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(initial_name);
            let part_path = part_path_for(&target_path);
            let meta_path = meta_path_for(&target_path);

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
                cookies: req.cookies.filter(|s| !s.trim().is_empty()),
                created_at_unix: unix_now(),
                segment_progress: Vec::new(),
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
                spawned = Some(Self::activate_item(&mut guard, idx));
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
        idx: usize,
    ) -> (DownloadItem, u8, watch::Receiver<StopReason>, Arc<AtomicU64>) {
        let segments = guard.segments_per_download;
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
            let max_concurrent = guard.max_concurrent;
            let mut started = Vec::new();

            // Start oldest queued items first (items are inserted at index 0 for newest-first UI).
            let queued_indices: Vec<usize> = guard
                .items
                .iter()
                .enumerate()
                .rev()
                .filter_map(|(idx, item)| {
                    matches!(item.status, DownloadStatus::Queued).then_some(idx)
                })
                .collect();

            for idx in queued_indices {
                if guard.active.len() >= max_concurrent {
                    break;
                }
                started.push(Self::activate_item(&mut guard, idx));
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
                            if *len == 0 {
                                1.0
                            } else {
                                (c.load(Ordering::Relaxed) as f64 / *len as f64).clamp(0.0, 1.0)
                                    as f32
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            updates.push((*id, current, ctrl.smoothed_speed.max(0.0) as u64, seg_fracs));
        }

        for (id, downloaded, speed_bps, seg_fracs) in updates {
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
        let should_persist = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            let removed_ctrl = guard.active.remove(&item.id);
            let resume_after_stop = removed_ctrl.as_ref().is_some_and(|c| c.resume_after_stop);

            if is_removed {
                guard.items.retain(|i| i.id != item.id);
            } else if let Some(entry) = guard.items.iter_mut().find(|i| i.id == item.id) {
                *entry = item.clone();
                match outcome {
                    Ok(()) => {
                        entry.status = DownloadStatus::Completed;
                        entry.speed_bps = 0;
                        entry.eta_secs = Some(0);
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
                        entry.status = DownloadStatus::Failed { error: msg };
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

        let probe = self.probe_url(item).await.map_err(TaskAbort::Failed)?;
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running => {}
        }

        // Update filename from Content-Disposition only if starting fresh (no existing .part).
        if existing_meta.is_none()
            && let Some(cd) = probe.content_disposition.as_deref()
        {
            let resolved = resolve_filename(Some(cd), &item.url, None);
            let sanitized = sanitize_windows_filename(&resolved);
            if sanitized != item.filename
                && let Some(parent) = item.target_path.parent()
            {
                let reserved: HashSet<String> = self
                    .state
                    .lock()
                    .map(|g| {
                        g.items
                            .iter()
                            .filter(|i| i.id != item.id)
                            .map(|i| i.target_path.to_string_lossy().to_ascii_lowercase())
                            .collect()
                    })
                    .unwrap_or_default();
                let new_target = deduplicate_path_avoiding(parent, &sanitized, &reserved);
                item.filename = new_target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(sanitized);
                item.part_path = part_path_for(&new_target);
                item.meta_path = meta_path_for(&new_target);
                item.target_path = new_target;
            }
        }

        let mut meta = match existing_meta {
            Some(m) if validators_match(&m, &probe) && m.total_bytes == probe.total_bytes => m,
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

            save_part_meta(&item.meta_path, &meta);

            let result = self
                .run_ranged_segments(
                    item,
                    &mut meta,
                    shared_file.clone(),
                    cancel_rx,
                    live_bytes,
                )
                .await;
            drop(shared_file);

            match result {
                Ok(()) => {}
                Err(RangedOutcome::ServerRestarted(resp)) => {
                    // Server returned 200 OK instead of 206 Partial Content (If-Range mismatch).
                    let _ = fs::remove_file(&item.meta_path);
                    let _ = fs::remove_file(&item.part_path);
                    item.downloaded_bytes = 0;
                    live_bytes.store(0, Ordering::Relaxed);
                    self.run_single_stream_from_response(item, *resp, cancel_rx, live_bytes)
                        .await?;
                }
                Err(RangedOutcome::Abort(TaskAbort::Removed)) => {
                    let _ = fs::remove_file(&item.part_path);
                    let _ = fs::remove_file(&item.meta_path);
                    return Err(TaskAbort::Removed);
                }
                Err(RangedOutcome::Abort(abort)) => {
                    save_part_meta(&item.meta_path, &meta);
                    item.downloaded_bytes = meta.segments.iter().map(|s| s.downloaded).sum();
                    return Err(abort);
                }
            }
        } else {
            // Single-stream fallback (ranges unsupported or unknown total length).
            let _ = fs::remove_file(&item.meta_path);
            item.downloaded_bytes = 0;
            live_bytes.store(0, Ordering::Relaxed);
            let resp = self
                .build_get_request(item)
                .send()
                .await
                .map_err(|e| TaskAbort::Failed(e.to_string()))?;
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

        // Atomic finalization: rename `.part` -> target, then remove `.meta`.
        atomic_fs::rename_with_retry(&item.part_path, &item.target_path)
            .map_err(|e| TaskAbort::Failed(e.to_string()))?;
        let _ = fs::remove_file(&item.meta_path);

        item.downloaded_bytes = live_bytes.load(Ordering::Relaxed);
        if item.total_bytes.is_none() {
            item.total_bytes = Some(item.downloaded_bytes);
        }
        Ok(())
    }

    async fn run_ranged_segments(
        &self,
        item: &DownloadItem,
        meta: &mut PartMeta,
        shared_file: Arc<File>,
        cancel_rx: &watch::Receiver<StopReason>,
        live_bytes: &Arc<AtomicU64>,
    ) -> Result<(), RangedOutcome> {
        let segment_counters: Vec<Arc<AtomicU64>> = meta
            .segments
            .iter()
            .map(|s| Arc::new(AtomicU64::new(s.downloaded)))
            .collect();

        if let Ok(guard) = self.state.lock()
            && let Some(ctrl) = guard.active.get(&item.id)
            && let Ok(mut seg_list) = ctrl.segment_counters.lock()
        {
            *seg_list = meta
                .segments
                .iter()
                .zip(segment_counters.iter())
                .map(|(s, c)| (Arc::clone(c), s.total_len()))
                .collect();
        }

        let (restart_tx, mut restart_rx) = watch::channel(false);
        let validator = meta
            .etag
            .clone()
            .or_else(|| meta.last_modified.clone());

        let mut join_set = JoinSet::new();
        for (idx, seg) in meta.segments.iter().enumerate() {
            if seg.is_complete() {
                continue;
            }
            let req = self.build_get_request(item).header(
                RANGE,
                format!("bytes={}-{}", seg.next_offset(), seg.end),
            );
            let req = req.header(ACCEPT_ENCODING, "identity");
            let req = if let Some(ref val) = validator {
                req.header(IF_RANGE, val)
            } else {
                req
            };

            let file = Arc::clone(&shared_file);
            let throttle = Arc::clone(&self.throttle);
            let seg_counter = Arc::clone(&segment_counters[idx]);
            let total_live = Arc::clone(live_bytes);
            let mut seg_cancel = cancel_rx.clone();
            let mut seg_restart = restart_rx.clone();
            let restart_signal = restart_tx.clone();
            let start_offset = seg.start;
            let expected_len = seg.total_len();

            join_set.spawn(async move {
                let resp = req
                    .send()
                    .await
                    .map_err(|e| SegmentErr::Failed(e.to_string()))?;

                if resp.status() == StatusCode::OK {
                    // Server ignored Range or If-Range failed: restart cleanly from byte 0.
                    let _ = restart_signal.send(true);
                    return Err(SegmentErr::RestartWithResponse(Box::new(resp)));
                }
                if resp.status() != StatusCode::PARTIAL_CONTENT {
                    return Err(SegmentErr::Failed(format!("HTTP {}", resp.status())));
                }

                let mut stream = resp.bytes_stream();
                let mut write_buf = Vec::with_capacity(WRITE_BUF_BYTES);
                let mut written = seg_counter.load(Ordering::Relaxed);
                let mut buf_offset = start_offset.saturating_add(written);

                let flush_buf = |buf: &mut Vec<u8>,
                                 offset: &mut u64,
                                 written_bytes: &mut u64|
                 -> Result<(), SegmentErr> {
                    if buf.is_empty() {
                        return Ok(());
                    }
                    write_all_at(&file, buf, *offset)
                        .map_err(|e| SegmentErr::Failed(e.to_string()))?;
                    let n = buf.len() as u64;
                    *offset = offset.saturating_add(n);
                    *written_bytes = written_bytes.saturating_add(n);
                    seg_counter.fetch_add(n, Ordering::Relaxed);
                    total_live.fetch_add(n, Ordering::Relaxed);
                    buf.clear();
                    Ok(())
                };

                loop {
                    tokio::select! {
                        biased;
                        _ = seg_cancel.changed() => {
                            match *seg_cancel.borrow() {
                                StopReason::Pause => {
                                    flush_buf(&mut write_buf, &mut buf_offset, &mut written)?;
                                    return Err(SegmentErr::Paused);
                                }
                                StopReason::CancelRemove => return Err(SegmentErr::Removed),
                                StopReason::Running => {}
                            }
                        }
                        _ = seg_restart.changed() => {
                            if *seg_restart.borrow() {
                                return Err(SegmentErr::SiblingRestarted);
                            }
                        }
                        chunk_opt = stream.next() => {
                            let Some(chunk_res) = chunk_opt else {
                                break;
                            };
                            let chunk = chunk_res.map_err(|e| SegmentErr::Failed(e.to_string()))?;
                            if chunk.is_empty() {
                                continue;
                            }
                            throttle.acquire(chunk.len()).await;
                            match *seg_cancel.borrow() {
                                StopReason::Pause => {
                                    flush_buf(&mut write_buf, &mut buf_offset, &mut written)?;
                                    return Err(SegmentErr::Paused);
                                }
                                StopReason::CancelRemove => return Err(SegmentErr::Removed),
                                StopReason::Running => {}
                            }

                            let remaining_in_seg = expected_len
                                .saturating_sub(written.saturating_add(write_buf.len() as u64))
                                as usize;
                            let to_copy = chunk.len().min(remaining_in_seg);
                            if to_copy > 0 {
                                write_buf.extend_from_slice(&chunk[..to_copy]);
                            }
                            if write_buf.len() >= WRITE_BUF_BYTES
                                || written.saturating_add(write_buf.len() as u64) >= expected_len
                            {
                                flush_buf(&mut write_buf, &mut buf_offset, &mut written)?;
                            }
                            if written >= expected_len {
                                break;
                            }
                        }
                    }
                }

                flush_buf(&mut write_buf, &mut buf_offset, &mut written)?;
                if seg_counter.load(Ordering::Relaxed) < expected_len {
                    return Err(SegmentErr::Failed("unexpected EOF in segment".to_string()));
                }
                Ok(())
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
                    sync_meta_from_counters(meta, &segment_counters);
                    save_part_meta(&item.meta_path, meta);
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
                                first_error = Some(err);
                            }
                        }
                        Err(join_err) => {
                            if first_error.is_none() {
                                first_error = Some(SegmentErr::Failed(join_err.to_string()));
                            }
                        }
                    }
                }
            }
        }

        sync_meta_from_counters(meta, &segment_counters);

        if let Some(resp) = restart_resp {
            return Err(RangedOutcome::ServerRestarted(Box::new(resp)));
        }

        if let Some(err) = first_error {
            return match err {
                SegmentErr::Paused => Err(RangedOutcome::Abort(TaskAbort::Paused)),
                SegmentErr::Removed => Err(RangedOutcome::Abort(TaskAbort::Removed)),
                SegmentErr::Failed(msg) => Err(RangedOutcome::Abort(TaskAbort::Failed(msg))),
                SegmentErr::SiblingRestarted | SegmentErr::RestartWithResponse(_) => {
                    Err(RangedOutcome::Abort(TaskAbort::Failed(
                        "unexpected segment restart".to_string(),
                    )))
                }
            };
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
                chunk_opt = stream.next() => {
                    let Some(chunk_res) = chunk_opt else {
                        break;
                    };
                    let chunk = chunk_res.map_err(|e| TaskAbort::Failed(e.to_string()))?;
                    if chunk.is_empty() {
                        continue;
                    }
                    self.throttle.acquire(chunk.len()).await;
                    match *cancel_watch.borrow() {
                        StopReason::Pause => {
                            flush_buf(&mut write_buf, &mut offset)?;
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
        Ok(())
    }

    async fn probe_url(&self, item: &DownloadItem) -> Result<ProbeResult, String> {
        let head_req = self
            .attach_headers(self.client.head(&item.url), item)
            .header(ACCEPT_ENCODING, "identity");
        let head_resp = head_req.send().await.map_err(|e| e.to_string())?;

        if head_resp.status().is_success() {
            let headers = head_resp.headers();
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
                total_bytes,
                supports_ranges,
                etag: header_str(headers, ETAG),
                last_modified: header_str(headers, LAST_MODIFIED),
                content_disposition: header_str(headers, CONTENT_DISPOSITION),
            });
        }

        // Fallback to GET with Range: bytes=0-0 when HEAD is rejected (405/501).
        if matches!(
            head_resp.status(),
            StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
        ) {
            let get_resp = self
                .build_get_request(item)
                .header(RANGE, "bytes=0-0")
                .header(ACCEPT_ENCODING, "identity")
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = get_resp.status();
            let headers = get_resp.headers();
            if status == StatusCode::RANGE_NOT_SATISFIABLE {
                let total_from_range = headers
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range_total);
                if total_from_range == Some(0) {
                    return Ok(ProbeResult {
                        total_bytes: Some(0),
                        supports_ranges: false,
                        etag: header_str(headers, ETAG),
                        last_modified: header_str(headers, LAST_MODIFIED),
                        content_disposition: header_str(headers, CONTENT_DISPOSITION),
                    });
                }
                return Err(format!("HTTP {status}"));
            }
            if !status.is_success() {
                return Err(format!("HTTP {status}"));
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

            return Ok(ProbeResult {
                total_bytes,
                supports_ranges,
                etag: header_str(headers, ETAG),
                last_modified: header_str(headers, LAST_MODIFIED),
                content_disposition: header_str(headers, CONTENT_DISPOSITION),
            });
        }

        Err(format!("HTTP {}", head_resp.status()))
    }

    fn build_get_request(&self, item: &DownloadItem) -> reqwest::RequestBuilder {
        self.attach_headers(self.client.get(&item.url), item)
    }

    fn attach_headers(
        &self,
        mut req: reqwest::RequestBuilder,
        item: &DownloadItem,
    ) -> reqwest::RequestBuilder {
        if let Some(ref ua) = item.user_agent {
            req = req.header(USER_AGENT, ua);
        }
        if let Some(ref referer) = item.referrer {
            req = req.header(REFERER, referer);
        }
        if let Some(ref cookies) = item.cookies {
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
        let persisted = {
            let Ok(guard) = self.state.lock() else {
                return;
            };
            PersistedState {
                items: guard.items.clone(),
            }
        };
        let _ = persisted.save_to(&self.state_path);
    }
}

struct ProbeResult {
    total_bytes: Option<u64>,
    supports_ranges: bool,
    etag: Option<String>,
    last_modified: Option<String>,
    content_disposition: Option<String>,
}

enum TaskAbort {
    Paused,
    Removed,
    Failed(String),
}

enum RangedOutcome {
    ServerRestarted(Box<Response>),
    Abort(TaskAbort),
}

enum SegmentErr {
    Paused,
    Removed,
    SiblingRestarted,
    RestartWithResponse(Box<Response>),
    Failed(String),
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

fn validators_match(meta: &PartMeta, probe: &ProbeResult) -> bool {
    if let (Some(a), Some(b)) = (&meta.etag, &probe.etag) {
        return a == b;
    }
    if let (Some(a), Some(b)) = (&meta.last_modified, &probe.last_modified) {
        return a == b;
    }
    meta.etag.is_none() && meta.last_modified.is_none()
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

fn sync_meta_from_counters(meta: &mut PartMeta, counters: &[Arc<AtomicU64>]) {
    for (seg, counter) in meta.segments.iter_mut().zip(counters.iter()) {
        seg.downloaded = counter.load(Ordering::Relaxed);
    }
}

fn load_part_meta(path: &Path) -> Option<PartMeta> {
    let raw = fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn save_part_meta(path: &Path, meta: &PartMeta) {
    if let Ok(bytes) = serde_json::to_vec(meta) {
        let _ = atomic_fs::write_atomic(path, &bytes);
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
}

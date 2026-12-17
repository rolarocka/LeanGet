use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue, REFERER, USER_AGENT};
use reqwest::{Client, StatusCode};
use tokio::sync::watch;
use url::Url;

use crate::config::{Config, MAX_STATE_ITEMS, PersistedState, ScheduleConfig, SiteRule};
use crate::core::archive::ZoneMark;
use crate::core::filename::{
    category_subfolder_for, deduplicate_path_avoiding, meta_path_for, part_path_for,
    resolve_filename, sanitize_windows_filename,
};
use crate::core::hash::extract_sha256_from_text;
use crate::core::http::{
    ProbeResult, build_redirectless_http_client, canonical_url, header_value_is_valid,
    referer_for_request, same_origin, sanitize_stored_url, strip_url_userinfo,
    strip_url_userinfo_str,
};
use crate::core::log_redact::redact_log_text;
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot,
    PendingPostProcessing, PersistedStats,
};
use crate::core::part_file::{load_part_meta, save_part_meta, unix_now};
use crate::core::remote_zip::{self, ExtractDestination, RemoteZipEntry, RemoteZipIndex};
use crate::core::state_persist::StatePersister;
use crate::core::throttle::GlobalThrottle;
use crate::core::update::{UpdateInfo, check_latest_release};
use crate::io::{atomic_fs, win32_window};

pub(in crate::core) const SNAPSHOT_INTERVAL_MS: u64 = 50; // 20 Hz max UI update rate
/// Maximum time a body read may stall before the transfer is failed (resets on every read).
pub(in crate::core) const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum time to wait for response headers before failing the attempt. Body reads keep using
/// [`READ_IDLE_TIMEOUT`]; this bound deliberately does not apply to the whole transfer.
pub(in crate::core) const REQUEST_HEADER_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("unsupported URL scheme (only http/https supported)")]
    UnsupportedScheme,
    #[error("download {0:?} not found")]
    NotFound(DownloadId),
    #[error("download id space exhausted")]
    IdSpaceExhausted,
    #[error("download queue is full ({0}-row limit); remove some rows before adding more")]
    QueueFull(usize),
    #[error("a power action is firing; refusing new downloads")]
    PowerActionFiring,
    #[error("LeanGet is shutting down")]
    ShuttingDown,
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
    #[error("downloads are blocked until the proxy configuration is fixed: {0}")]
    ProxyInvalid(String),
}

impl EngineError {
    /// The underlying reason without the user-facing "downloads are blocked" prefix. Stored in
    /// `proxy_error` so the per-download error does not repeat the prefix.
    fn proxy_reason(&self) -> String {
        match self {
            Self::ProxyInvalid(reason) => reason.clone(),
            other => other.to_string(),
        }
    }
}

pub fn build_engine_runtime() -> Result<tokio::runtime::Runtime, std::io::Error> {
    // P-05: two workers starved up to 48 rustls streams plus the ticker; scale with the
    // machine but keep the cap modest for the UI thread and the blocking pool.
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(2);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name("leanget-net")
        .enable_all()
        .build()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum StopReason {
    Running,
    Pause,
    CancelRemove,
    /// Explicitly abort only the post-processing (SHA-256 / auto-extract) of a
    /// 'Finalizing' row (external review LG-001). 'Pause' must never abort
    /// post-processing: 'pause_all()' runs on quit and would otherwise silently
    /// skip the hash check and extraction for good.
    CancelPostProcessing,
}

/// `(downloaded_bytes, current_segment_length)` per segment; length shrinks if its tail is stolen.
pub(in crate::core) type SegmentCounterList = Arc<Mutex<Vec<(Arc<AtomicU64>, Arc<AtomicU64>)>>>;

pub(in crate::core) struct ActiveControl {
    pub(in crate::core) cancel_tx: watch::Sender<StopReason>,
    pub(in crate::core) live_bytes: Arc<AtomicU64>,
    pub(in crate::core) last_sample_bytes: u64,
    pub(in crate::core) last_sample_at: Instant,
    pub(in crate::core) smoothed_speed: f64,
    /// Slowly-averaged speed used only for the ETA, so the remaining time does not jitter with
    /// bursty network/write throughput. Zero until the first non-zero sample.
    pub(in crate::core) eta_speed: f64,
    /// Seconds of speed samples collected so far; the ETA stays hidden during the warm-up.
    pub(in crate::core) eta_warm_secs: f64,
    /// Remaining seconds as currently shown. It counts down on its own and is only nudged
    /// towards each new estimate, so the display never jumps with throughput noise.
    pub(in crate::core) eta_shown: Option<f64>,
    pub(in crate::core) eta_shown_at: Option<Instant>,
    pub(in crate::core) resume_after_stop: bool,
    /// Set by `cancel_remove(.., true)`: also delete the target if the task finishes anyway.
    pub(in crate::core) delete_target_on_remove: bool,
    pub(in crate::core) segment_counters: SegmentCounterList,
}

/// Time constant of the ETA speed average: long enough to ride out throughput bursts.
const ETA_SPEED_TAU_SECS: f64 = 8.0;

/// One step of a time-based exponential moving average, independent of the sampling interval.
/// The first non-zero sample seeds the average.
fn ema_step(prev: f64, sample: f64, dt_secs: f64, tau_secs: f64) -> f64 {
    if prev <= 0.0 {
        return sample.max(0.0);
    }
    let alpha = 1.0 - (-dt_secs.max(0.0) / tau_secs).exp();
    prev + (sample - prev) * alpha
}

/// The ETA stays hidden until this many seconds of speed samples exist.
const ETA_WARMUP_SECS: f64 = 3.0;
/// How slowly the shown ETA is pulled towards a new estimate.
const ETA_SMOOTH_TAU_SECS: f64 = 10.0;

/// Advances the shown remaining time: it counts down by `dt_secs` on its own and is only nudged
/// towards `estimate`, so throughput noise cannot make the display jump. `None` input seeds from
/// the estimate; a missing estimate just keeps counting down.
fn eta_countdown_step(shown: Option<f64>, estimate: Option<f64>, dt_secs: f64) -> Option<f64> {
    let dt = dt_secs.max(0.0);
    let projected = shown.map(|s| (s - dt).max(0.0));
    match (projected, estimate) {
        (None, estimate) => estimate,
        (Some(p), None) => Some(p),
        (Some(p), Some(e)) => Some(p + (e - p) * (1.0 - (-dt / ETA_SMOOTH_TAU_SECS).exp())),
    }
}

/// Remaining whole seconds to display for one active download, updating its countdown state.
fn stable_eta_secs(
    ctrl: &mut ActiveControl,
    total: u64,
    downloaded: u64,
    eta_speed_bps: u64,
    now: Instant,
) -> Option<u64> {
    let dt = ctrl
        .eta_shown_at
        .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
    ctrl.eta_shown_at = Some(now);
    if downloaded >= total {
        ctrl.eta_shown = None;
        return Some(0);
    }
    if ctrl.eta_warm_secs < ETA_WARMUP_SECS {
        return None;
    }
    let estimate = (eta_speed_bps > 0).then(|| (total - downloaded) as f64 / eta_speed_bps as f64);
    ctrl.eta_shown = eta_countdown_step(ctrl.eta_shown, estimate, dt);
    ctrl.eta_shown.map(|secs| secs.round() as u64)
}

pub(in crate::core) const HOST_BACKOFF_SECS: u64 = 120;
/// Starts that may pick up the same interrupted post-processing again. Bounded so a file that
/// takes the process down cannot do so on every start.
pub(in crate::core) const MAX_POST_PROCESSING_RESUMES: u8 = 2;
pub(in crate::core) const HOST_CAP_LIMIT: usize = 64;

pub(in crate::core) struct EngineState {
    /// Copy-on-write download rows, each row individually `Arc`-shared (LG-005).
    /// `Arc::make_mut` on the deque clones only the pointer spine when a published
    /// snapshot still holds the previous list, and `Arc::make_mut` per row clones
    /// solely the actively-updated rows, so a 20 Hz sample never deep-clones history.
    pub(in crate::core) items: Arc<VecDeque<Arc<DownloadItem>>>,
    /// Bumped only when rows are inserted or removed (not on progress updates).
    pub(in crate::core) ids_revision: u64,
    pub(in crate::core) next_id: u64,
    /// Maximum live rows kept in memory and persisted (LG-001 intake cap). Set once
    /// from `MAX_STATE_ITEMS`; tests lower it to exercise the boundary cheaply.
    pub(in crate::core) item_cap: usize,
    pub(in crate::core) max_concurrent: usize,
    pub(in crate::core) segments_per_download: u8,
    pub(in crate::core) download_dir: PathBuf,
    pub(in crate::core) organize_by_file_type: bool,
    pub(in crate::core) auto_extract_zip: bool,
    pub(in crate::core) recycle_archive_after_extract: bool,
    pub(in crate::core) write_zone_identifier: bool,
    pub(in crate::core) site_rules: Vec<SiteRule>,
    pub(in crate::core) schedule: ScheduleConfig,
    pub(in crate::core) stats: PersistedStats,
    pub(in crate::core) active: HashMap<DownloadId, ActiveControl>,
    /// Queue-ordered priority IDs requested via `download_next` (started ahead of regular FIFO).
    pub(in crate::core) priority_ids: Vec<DownloadId>,
    /// Rows whose post-processing this run picked up again, with the attempt count.
    pub(in crate::core) post_resumes: HashMap<DownloadId, u8>,
    /// Interrupted post-processing loaded from disk and not picked up (yet). Saved back, so an
    /// instance that never resumes does not lose it.
    pub(in crate::core) deferred_post_processing: Vec<PendingPostProcessing>,
    /// Rows whose resume metadata is being rewritten for a new URL; they must not start.
    pub(in crate::core) relinking: HashSet<DownloadId>,
    /// Scratch map for `sample_active_progress`: taken out at the start of a
    /// tick and stored back cleared at the end, so the 20 Hz sampler reuses
    /// its allocation instead of allocating a fresh map every tick.
    pub(in crate::core) sample_updates: HashMap<DownloadId, (u64, u64, u64)>,
}

impl EngineState {
    /// Makes room for one incoming row without exceeding `item_cap` (LG-001):
    /// the oldest `Completed`/`Failed` rows without a registered task are pruned
    /// (oldest = tail, since rows are newest-first). If every row is still live,
    /// intake is refused with `QueueFull` instead of growing past the persisted
    /// cap. Nothing is mutated unless enough victims exist.
    fn prune_oldest_terminal_for_capacity(&mut self, cap: usize) -> Result<usize, EngineError> {
        if self.items.len() < cap {
            return Ok(0);
        }
        let need = self.items.len() - cap + 1;
        let mut victims = Vec::with_capacity(need);
        for item in self.items.iter().rev() {
            if victims.len() == need {
                break;
            }
            let terminal = matches!(
                item.status,
                DownloadStatus::Completed | DownloadStatus::Failed { .. }
            );
            if terminal && !self.active.contains_key(&item.id) {
                victims.push(item.id);
            }
        }
        if victims.len() < need {
            return Err(EngineError::QueueFull(cap));
        }
        let victims: HashSet<DownloadId> = victims.into_iter().collect();
        let items = Arc::make_mut(&mut self.items);
        items.retain(|item| !victims.contains(&item.id));
        self.priority_ids.retain(|id| !victims.contains(id));
        self.deferred_post_processing
            .retain(|entry| !victims.contains(&entry.id));
        self.post_resumes.retain(|id, _| !victims.contains(id));
        self.ids_revision = self.ids_revision.wrapping_add(1);
        Ok(victims.len())
    }

    /// Mutable access to one shared row: the deque spine is cloned only
    /// when a published snapshot still holds it, and the row itself only
    /// when it is still shared (LG-005).
    pub(in crate::core) fn item_mut(&mut self, id: DownloadId) -> Option<&mut DownloadItem> {
        Arc::make_mut(&mut self.items)
            .iter_mut()
            .find(|i| i.id == id)
            .map(Arc::make_mut)
    }
}

pub struct DownloadEngine {
    pub(in crate::core) runtime: tokio::runtime::Handle,
    /// Transport/proxy settings without automatic redirects: probe and transfer paths
    /// rebuild each hop through the origin guard to strip the referrer on a cross-origin
    /// redirect. The single client for all engine traffic (P-05 removed the unused
    /// follow-redirects duplicate).
    /// Shared so ranged workers can re-read the current client before every attempt: a proxy
    /// change in Settings then applies to segments that have not started yet (LG-015).
    pub(in crate::core) transfer_client: Arc<RwLock<Client>>,
    /// Set when `proxy_url` could not be parsed. The app stays open, but every download is
    /// blocked instead of silently falling back to a direct connection.
    pub(in crate::core) proxy_error: RwLock<Option<String>>,
    pub(in crate::core) read_idle_timeout: Duration,
    pub(in crate::core) header_timeout: Duration,
    pub(in crate::core) throttle: Arc<GlobalThrottle>,
    pub(in crate::core) host_caps: Arc<Mutex<HashMap<String, (u8, Instant)>>>,
    pub(in crate::core) state: Arc<Mutex<EngineState>>,
    pub(in crate::core) state_persister: StatePersister,
    /// spawn_blocking persist jobs currently running (tracked so quit can wait
    /// them out before releasing the IPC pipe; see `wait_for_persist_jobs`).
    pub(in crate::core) persist_jobs_in_flight: Arc<AtomicUsize>,
    /// Fire-and-forget file-deletion jobs (cancel-remove cleanup, relink
    /// orphan meta, startup sweep); tracked so quit can wait boundedly —
    /// a late delete must never land on a successor instance's files.
    pub(in crate::core) deletion_jobs_in_flight: Arc<AtomicUsize>,
    /// In-flight Remote-ZIP inspect/extract operations (counted so the
    /// power-action busy check sees them; they register no download task).
    pub(in crate::core) zip_jobs_in_flight: Arc<AtomicUsize>,
    /// Set while a sleep/shutdown power action fires: `add_download` refuses
    /// new work so intake cannot race the OS power call.
    pub(in crate::core) power_firing: Arc<AtomicBool>,
    /// Set at quit start: schedule/add/resume paths refuse new work so tray
    /// callbacks, the resume thread and the schedule tick cannot mutate
    /// state after the final flushes.
    pub(in crate::core) shutting_down: Arc<AtomicBool>,
    /// Latched by the final quit flush: late persist jobs/dirty marks become
    /// no-ops so a wedged task finishing after the waits cannot rename a
    /// stale snapshot over a successor instance's file.
    pub(in crate::core) final_flush_done: Arc<AtomicBool>,
    /// Depth counter suppressing snapshot publishes during batch intake:
    /// each publish is an O(n) snapshot build, so a 200-item batch would
    /// otherwise rebuild the whole list per item.
    pub(in crate::core) publish_hold: AtomicUsize,
    pub(in crate::core) snapshot_tx: watch::Sender<EngineSnapshot>,
    pub(in crate::core) ticker_running: AtomicBool,
    /// Lets a test hold a task between the final rename and its post-processing.
    #[cfg(test)]
    pub(in crate::core) post_processing_gate: Mutex<Option<Arc<PostProcessingGate>>>,
    /// Lets a test hold a task after auto-extraction was persisted and before finish/recycle.
    #[cfg(test)]
    pub(in crate::core) post_extract_gate: Mutex<Option<Arc<PostProcessingGate>>>,
    /// Lets a test force the resume-metadata rewrite in `replace_url_and_cookies` to fail.
    #[cfg(test)]
    pub(in crate::core) fail_meta_save: AtomicBool,
    /// Lets a test force `run_download_task` to panic at entry (LG-007 guard proof).
    #[cfg(test)]
    pub(in crate::core) force_task_panic: AtomicBool,
}

#[cfg(test)]
#[derive(Default)]
pub(in crate::core) struct PostProcessingGate {
    pub(in crate::core) reached: tokio::sync::Notify,
    pub(in crate::core) release: tokio::sync::Notify,
}

/// Request headers for a Remote-ZIP Range request, mirroring the download's browser context.
/// Cookies are only sent to the item's own origin; a cross-origin redirect target gets the
/// origin-only referrer, exactly like the download path.
pub fn remote_zip_headers(item: &DownloadItem, url: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(value) = item
        .user_agent
        .as_deref()
        .and_then(|ua| HeaderValue::from_str(ua).ok())
    {
        headers.insert(USER_AGENT, value);
    }
    if same_origin(&item.url, url)
        && let Some(value) = item
            .cookies
            .as_deref()
            .and_then(|cookies| HeaderValue::from_str(cookies).ok())
    {
        headers.insert(COOKIE, value);
    }
    if same_origin(&item.url, url)
        && let Some(value) = item
            .url_auth_header
            .as_deref()
            .and_then(|auth| HeaderValue::from_str(auth).ok())
    {
        headers.insert(AUTHORIZATION, value);
    }
    if let Some(value) = item
        .referrer
        .as_deref()
        .and_then(|referrer| referer_for_request(referrer, url))
        .and_then(|referrer| HeaderValue::from_str(&referrer).ok())
    {
        headers.insert(REFERER, value);
    }
    headers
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

    pub(in crate::core) fn new_with_read_timeout(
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

    pub(in crate::core) fn new_with_timeouts(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
        read_idle_timeout: Duration,
        header_timeout: Duration,
    ) -> Result<Arc<Self>, EngineError> {
        let proxy_url = config.proxy_url.as_deref();
        let (transfer_client, proxy_error) = match build_redirectless_http_client(proxy_url) {
            Ok(client) => (client, None),
            Err(err) if proxy_url.is_some() => {
                // An invalid proxy must not exit before the UI: keep the app open and block
                // downloads so an intended proxy never degrades silently to a direct connection.
                (
                    build_redirectless_http_client(None)?,
                    Some(err.proxy_reason()),
                )
            }
            Err(err) => return Err(err),
        };
        // A proxy sealed for another user/machine was dropped at load: block
        // downloads (like an invalid proxy) until the user reconfigures one,
        // instead of silently connecting directly.
        let proxy_error = if config.proxy_unseal_failed && proxy_error.is_none() {
            Some(
                "proxy could not be decrypted (sealed for a different Windows user or machine); \
                 downloads are blocked until a proxy is reconfigured"
                    .to_string(),
            )
        } else {
            proxy_error
        };

        let max_id = persisted.items.iter().map(|i| i.id.0).max().unwrap_or(0);
        let throttle = Arc::new(GlobalThrottle::new(config.global_speed_limit_bps));

        // LG-019: state files written before this change may still carry userinfo in the
        // URL/referrer. Scrub them at load so the next save cannot re-persist credentials;
        // the extracted Authorization value stays memory-only.
        let mut persisted_items = persisted.items;
        for item in &mut persisted_items {
            let (clean_url, auth) = sanitize_stored_url(&item.url);
            item.url = clean_url;
            if item.url_auth_header.is_none() {
                item.url_auth_header = auth;
            }
            item.had_url_auth = item.had_url_auth || item.url_auth_header.is_some();
            if let Some(referrer) = &item.referrer {
                item.referrer = Some(strip_url_userinfo_str(referrer));
            }
        }

        let initial_state = EngineState {
            items: Arc::new(
                persisted_items
                    .into_iter()
                    .map(Arc::new)
                    .collect::<std::collections::VecDeque<_>>(),
            ),
            ids_revision: 0,
            next_id: max_id.saturating_add(1),
            item_cap: MAX_STATE_ITEMS,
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
            post_resumes: HashMap::new(),
            deferred_post_processing: persisted.post_processing,
            relinking: HashSet::new(),
            sample_updates: HashMap::new(),
        };

        let initial_snapshot = build_snapshot(&initial_state, throttle.limit_bps());
        let (snapshot_tx, _) = watch::channel(initial_snapshot);
        let state = Arc::new(Mutex::new(initial_state));
        let state_save_lock = Arc::new(Mutex::new(()));
        let state_persister =
            StatePersister::new(Arc::clone(&state), state_path, Arc::clone(&state_save_lock))?;

        Ok(Arc::new(Self {
            runtime,
            transfer_client: Arc::new(RwLock::new(transfer_client)),
            proxy_error: RwLock::new(proxy_error),
            read_idle_timeout,
            header_timeout,
            throttle,
            host_caps: Arc::new(Mutex::new(HashMap::new())),
            state,
            state_persister,
            persist_jobs_in_flight: Arc::new(AtomicUsize::new(0)),
            deletion_jobs_in_flight: Arc::new(AtomicUsize::new(0)),
            zip_jobs_in_flight: Arc::new(AtomicUsize::new(0)),
            power_firing: Arc::new(AtomicBool::new(false)),
            shutting_down: Arc::new(AtomicBool::new(false)),
            final_flush_done: Arc::new(AtomicBool::new(false)),
            publish_hold: AtomicUsize::new(0),
            snapshot_tx,
            ticker_running: AtomicBool::new(false),
            #[cfg(test)]
            post_processing_gate: Mutex::new(None),
            #[cfg(test)]
            post_extract_gate: Mutex::new(None),
            #[cfg(test)]
            fail_meta_save: AtomicBool::new(false),
            #[cfg(test)]
            force_task_panic: AtomicBool::new(false),
        }))
    }

    /// Finishes SHA-256 and extraction for downloads that a quit or crash interrupted after the
    /// final rename. Only the instance that owns the state file may call this: smoke runs and
    /// instances without IPC share it. The attempt is saved before any work starts. Returns how
    /// many downloads were given up after [`MAX_POST_PROCESSING_RESUMES`] interrupted attempts.
    pub fn resume_interrupted_post_processing(self: &Arc<Self>) -> usize {
        if self.shutting_down.load(Ordering::SeqCst) {
            return 0;
        }
        // WHY: `is_file()` is disk I/O; collect the pending entries and their rows under the
        // lock, probe the filesystem only after the guard is dropped (see
        // `find_existing_completed`), then take the lock again for the state updates.
        let (taken, candidates) = {
            let Ok(guard) = self.state.lock() else {
                return 0;
            };
            // Clone, do NOT take: entries stay in `deferred_post_processing`
            // (and thus in every persisted snapshot) while probing, so a
            // quit that detaches this thread mid-probe cannot lose them.
            // They are removed below only once classified (started /
            // given-up / row-gone); unstarted ones simply remain.
            let pending = guard.deferred_post_processing.clone();
            let candidates: Vec<(PendingPostProcessing, PathBuf, bool)> = pending
                .iter()
                .filter_map(|entry| {
                    guard
                        .items
                        .iter()
                        .find(|item| {
                            item.id == entry.id
                                && matches!(item.status, DownloadStatus::Completed)
                                // Ids are re-derived as max+1 on load: a reused
                                // id must not inherit a deferred entry that was
                                // recorded for a different target path.
                                && (entry.target_path.as_os_str().is_empty()
                                    || entry.target_path == item.target_path)
                        })
                        .map(|item| {
                            // RB-15: a crash after extraction (and/or hash) was persisted but
                            // before the final Completed persist leaves an entry whose work is
                            // already done; drop it instead of re-extracting into a duplicate
                            // folder (or waiting forever when the archive was recycled).
                            let work_done = item.post_extract_done
                                && (item.expected_sha256.is_none()
                                    || item.sha256_verified.is_some()
                                    || item.sha256_error.is_some());
                            (entry.clone(), item.target_path.clone(), work_done)
                        })
                })
                .collect();
            (!pending.is_empty(), candidates)
        };

        let mut given_up = 0usize;
        let mut given_up_entries: Vec<PendingPostProcessing> = Vec::new();
        let auto_extract_zip = self
            .state
            .lock()
            .map(|guard| guard.auto_extract_zip)
            .unwrap_or(false);
        let mut ready = Vec::with_capacity(candidates.len());
        let mut kept = Vec::new();
        let mut finished = Vec::new();
        for (entry, target_path, work_done) in candidates {
            // Per-entry stop: entries never left the state (see clone
            // above), so returning here leaves every unstarted entry
            // persisted for the next start - no hand-back needed.
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return given_up;
            }
            if work_done {
                finished.push(entry);
                continue;
            }
            if !target_path.is_file() {
                // WHY: the download folder can be a network or removable volume that is not
                // mounted yet. Dropping the entry here would lose the requested verification or
                // extraction forever; keep it while the row still exists and retry next start.
                kept.push(entry);
                continue;
            }
            if entry.resumes >= MAX_POST_PROCESSING_RESUMES {
                given_up += 1;
                given_up_entries.push(entry);
                continue;
            }
            ready.push((entry, target_path));
        }

        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            // Entries never left the state (clone above), so returning
            // here persists every unstarted one for the next start.
            return given_up;
        }
        let mut started = Vec::new();
        if !ready.is_empty()
            && let Ok(mut guard) = self.state.lock()
        {
            for (entry, probed_path) in ready {
                if self.shutting_down.load(Ordering::SeqCst)
                    || self.power_firing.load(Ordering::SeqCst)
                {
                    // Gate claimed while waiting for the lock: stop starting
                    // work. Unstarted entries remain in the state (clone
                    // above) for the next start.
                    break;
                }
                // The probe ran without the lock: a row may have been removed or re-targeted
                // since. Never start work for a row that is no longer the probed one.
                let Some(idx) = guard.items.iter().position(|item| {
                    item.id == entry.id
                        && matches!(item.status, DownloadStatus::Completed)
                        && item.target_path == probed_path
                }) else {
                    continue;
                };
                guard.post_resumes.insert(entry.id, entry.resumes + 1);
                let items = Arc::make_mut(&mut guard.items);
                let item = Arc::make_mut(&mut items[idx]);
                item.status = DownloadStatus::Finalizing;
                item.eta_secs = Some(0);
                let item = item.clone();
                let (cancel_rx, live_bytes) =
                    Self::register_task(&mut guard, item.id, item.downloaded_bytes);
                started.push((item, cancel_rx, live_bytes));
            }
        }
        // Cleanup pass (entries were cloned, never taken — see above):
        // remove only entries that were started, given up, or whose row
        // vanished while probing (user cancelled). Everything else —
        // kept-for-missing-file and unstarted — stays deferred.
        {
            let started_ids: std::collections::HashSet<DownloadId> =
                started.iter().map(|item| item.0.id).collect();
            let given_up_ids: std::collections::HashSet<DownloadId> =
                given_up_entries.iter().map(|e| e.id).collect();
            let kept_ids: std::collections::HashSet<DownloadId> =
                kept.iter().map(|e| e.id).collect();
            let finished_ids: std::collections::HashSet<DownloadId> =
                finished.iter().map(|e| e.id).collect();
            if let Ok(mut guard) = self.state.lock() {
                let before = guard.deferred_post_processing.len();
                let live_ids: std::collections::HashSet<DownloadId> =
                    guard.items.iter().map(|item| item.id).collect();
                guard.deferred_post_processing.retain(|entry| {
                    if started_ids.contains(&entry.id)
                        || given_up_ids.contains(&entry.id)
                        || finished_ids.contains(&entry.id)
                    {
                        return false;
                    }
                    // Kept entry whose row was removed mid-probe: discard.
                    if kept_ids.contains(&entry.id) && !live_ids.contains(&entry.id) {
                        return false;
                    }
                    true
                });
                if guard.deferred_post_processing.len() != before {
                    crate::io::diag::note(&format!(
                        "post-processing kept for {} download(s) whose file is not available yet",
                        kept.iter()
                            .filter(|e| guard.items.iter().any(|i| i.id == e.id))
                            .count()
                    ));
                }
                // RB-16: dropping the entry must not leave a `Completed` row looking as if the
                // requested verification/extraction never existed. Record the abandoned steps
                // on the row (persisted like any other post-processing failure) so the UI shows
                // "Hash failed" / "Extract: ..." instead of a silent success.
                for entry in &given_up_entries {
                    let Some(item) = guard.item_mut(entry.id) else {
                        continue;
                    };
                    if item.expected_sha256.is_some()
                        && item.sha256_verified.is_none()
                        && item.sha256_error.is_none()
                    {
                        item.sha256_error = Some(
                            "SHA-256 verification abandoned after repeated interruptions during post-processing"
                                .to_string(),
                        );
                    }
                    if auto_extract_zip
                        && item.extract_error.is_none()
                        && crate::core::archive::is_supported_archive(&item.target_path)
                    {
                        item.extract_error = Some(
                            "Extraction abandoned after repeated interruptions during post-processing"
                                .to_string(),
                        );
                    }
                }
            }
        }
        if taken {
            self.persist_state();
        }
        if started.is_empty() {
            if given_up > 0 {
                self.publish_snapshot();
            }
            return given_up;
        }
        self.publish_snapshot();
        self.ensure_ticker();
        for (item, cancel_rx, live_bytes) in started {
            // No spawn-time gate check needed here: execute_download's
            // Finalizing entry lands in post_process, whose cancel check
            // includes shutdown/power/final-flush and returns at once
            // (row stays Finalizing for the next start).
            let engine = Arc::clone(self);
            self.runtime.spawn(async move {
                engine
                    .run_download_task(item, 1, cancel_rx, live_bytes)
                    .await;
            });
        }
        given_up
    }

    /// Blocks until no post-processing is running, at most for `limit`. Called on quit while the
    /// runtime is still alive: work that ends during the grace period gets recorded as done
    /// instead of being repeated at the next start. Not for use on a runtime thread.
    pub fn wait_for_post_processing(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            let running = self.state.lock().is_ok_and(|guard| {
                guard.items.iter().any(|item| {
                    matches!(item.status, DownloadStatus::Finalizing)
                        && guard.active.contains_key(&item.id)
                })
            });
            if !running {
                // The finishing task sets the final status and removes itself from `active` in
                // one lock, but publishes the snapshot only after persisting. Publish the
                // quiescent state so callers reading `snapshot()` right after the wait do not see
                // the stale `Finalizing` row.
                self.publish_snapshot();
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Blocks until no active work (transfers or their post-processing) is running, at most for
    /// `limit`. Called on quit after `pause_all` while the runtime is still alive: a transfer that
    /// ends during the grace period flushes its resume metadata instead of being lost. Not for use
    /// on a runtime thread.
    /// Bounded wait for in-flight relinks: a relink rewrites the row URL
    /// and the `.meta` URL in two steps, and a state snapshot taken between
    /// them would persist a mismatched pair (next start discards the part).
    pub fn wait_for_relink_idle(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            let idle = self
                .state
                .lock()
                .map(|guard| guard.relinking.is_empty())
                .unwrap_or(true);
            if idle {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn wait_for_active_tasks(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            let running = self.state.lock().is_ok_and(|guard| {
                !guard.active.is_empty()
                    || guard
                        .items
                        .iter()
                        .any(|item| matches!(item.status, DownloadStatus::Finalizing))
            });
            if !running {
                // See `wait_for_post_processing`: publish the quiescent state before returning.
                self.publish_snapshot();
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Call on an orderly quit before the final state write: being asked to quit is not the
    /// crash that the resume limit protects against.
    pub fn forgive_interrupted_post_processing(&self) {
        if let Ok(mut guard) = self.state.lock() {
            for resumes in guard.post_resumes.values_mut() {
                *resumes = 0;
            }
            // Deferred (volume-not-mounted) entries carry their own resume
            // counters and are persisted verbatim; zero those too or a
            // quit-right-after-startup cycle burns the retry budget.
            for entry in guard.deferred_post_processing.iter_mut() {
                entry.resumes = 0;
            }
        }
    }

    /// Takes a concurrency slot for `id` and returns what its task needs to observe.
    fn register_task(
        guard: &mut EngineState,
        id: DownloadId,
        initial_bytes: u64,
    ) -> (watch::Receiver<StopReason>, Arc<AtomicU64>) {
        let (cancel_tx, cancel_rx) = watch::channel(StopReason::Running);
        let live_bytes = Arc::new(AtomicU64::new(initial_bytes));
        guard.active.insert(
            id,
            ActiveControl {
                cancel_tx,
                live_bytes: Arc::clone(&live_bytes),
                last_sample_bytes: initial_bytes,
                last_sample_at: Instant::now(),
                smoothed_speed: 0.0,
                eta_speed: 0.0,
                eta_warm_secs: 0.0,
                eta_shown: None,
                eta_shown_at: None,
                resume_after_stop: false,
                delete_target_on_remove: false,
                segment_counters: Arc::new(Mutex::new(Vec::new())),
            },
        );
        (cancel_rx, live_bytes)
    }

    pub(in crate::core) fn transfer_http_client(&self) -> Client {
        self.transfer_client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Error text when the configured proxy could not be parsed. Downloads stay blocked while
    /// this is set, so the user can open Settings and correct the value.
    pub fn proxy_config_error(&self) -> Option<String> {
        self.proxy_error
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_proxy_error(&self, message: Option<String>) {
        if let Ok(mut guard) = self.proxy_error.write() {
            *guard = message;
        }
    }

    /// Rebuilds the underlying HTTP clients with an optional proxy URL (`http://host:port`).
    /// A value that cannot be parsed leaves the previous clients in place and blocks downloads.
    ///
    /// A successful change also resumes scheduling: while the proxy was invalid every queued
    /// download was parked, so without this the queue would idle until the next 30 s tick.
    pub fn set_proxy(self: &Arc<Self>, proxy_url: Option<&str>) -> Result<(), EngineError> {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return Err(EngineError::ShuttingDown);
        }
        let next_transfer = build_redirectless_http_client(proxy_url).inspect_err(|err| {
            self.set_proxy_error(Some(err.proxy_reason()));
        })?;
        if let Ok(mut guard) = self.transfer_client.write() {
            *guard = next_transfer;
        }
        self.set_proxy_error(None);
        self.schedule_queue();
        Ok(())
    }

    pub fn set_auto_extract_zip(&self, enabled: bool) {
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            guard.auto_extract_zip = enabled;
        }
    }

    pub fn set_recycle_archive_after_extract(&self, enabled: bool) {
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            guard.recycle_archive_after_extract = enabled;
        }
    }

    pub fn set_write_zone_identifier(&self, enabled: bool) {
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            guard.write_zone_identifier = enabled;
        }
    }

    pub fn set_site_rules(&self, rules: Vec<SiteRule>) {
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            guard.site_rules = rules;
        }
    }

    pub fn set_schedule(self: &Arc<Self>, schedule: ScheduleConfig) {
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            guard.schedule = schedule;
        }
        self.schedule_queue();
    }

    pub fn tick_schedule(self: &Arc<Self>) {
        self.schedule_queue();
    }

    pub async fn check_for_updates(&self) -> Result<UpdateInfo, String> {
        if let Some(message) = self.proxy_config_error() {
            return Err(format!(
                "Downloads and network requests are blocked until the proxy configuration is fixed: {message}"
            ));
        }
        let client = self.transfer_http_client();
        check_latest_release(&client, env!("CARGO_PKG_VERSION")).await
    }

    /// Velopack update manager for an installed copy (`None` for portable and development
    /// builds), wired to the engine's proxy-aware client and runtime. Blocking: call it from a
    /// background thread.
    pub fn installed_update_manager(&self) -> Result<Option<velopack::UpdateManager>, String> {
        if let Some(message) = self.proxy_config_error() {
            return Err(format!(
                "Downloads and network requests are blocked until the proxy configuration is fixed: {message}"
            ));
        }
        crate::core::app_update::installed_manager(
            self.transfer_http_client(),
            self.runtime.clone(),
        )
    }

    /// Handle to the engine's Tokio runtime for UI-initiated HTTP work (Remote-ZIP inspection).
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime.clone()
    }

    /// Lists a remote ZIP archive's entries via HTTP Range requests (no full download).
    pub async fn inspect_remote_zip(
        &self,
        url: &str,
        headers: &HeaderMap,
        cancel: &tokio::sync::watch::Receiver<()>,
    ) -> Result<RemoteZipIndex, String> {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return Err("shutting down".to_string());
        }
        if let Some(message) = self.proxy_config_error() {
            return Err(format!(
                "Remote-ZIP access is blocked until the proxy configuration is fixed: {message}"
            ));
        }
        self.zip_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        if self.shutting_down.load(Ordering::SeqCst)
            || self.power_firing.load(Ordering::SeqCst)
            || self.final_flush_done.load(Ordering::SeqCst)
        {
            self.zip_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err("shutting down".to_string());
        }
        struct ZipJobGuard(Arc<AtomicUsize>);
        impl Drop for ZipJobGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _zip_guard = ZipJobGuard(Arc::clone(&self.zip_jobs_in_flight));
        let client = self.transfer_http_client();
        remote_zip::inspect_remote_zip(&client, url, headers, cancel)
            .await
            // LG-009: reqwest errors can embed the full signed URL / userinfo.
            .map_err(|err| redact_log_text(&err.to_string()))
    }

    /// Extracts the selected entries of a remote ZIP directly through Ranged requests.
    pub async fn extract_remote_zip_entries(
        &self,
        url: &str,
        headers: &HeaderMap,
        cancel: &tokio::sync::watch::Receiver<()>,
        entries: &[RemoteZipEntry],
        validator: Option<&str>,
        dest_root: PathBuf,
    ) -> Result<Vec<PathBuf>, String> {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return Err("shutting down".to_string());
        }
        if let Some(message) = self.proxy_config_error() {
            return Err(format!(
                "Remote-ZIP extraction is blocked until the proxy configuration is fixed: {message}"
            ));
        }
        self.zip_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        if self.shutting_down.load(Ordering::SeqCst)
            || self.power_firing.load(Ordering::SeqCst)
            || self.final_flush_done.load(Ordering::SeqCst)
        {
            self.zip_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err("shutting down".to_string());
        }
        struct ZipJobGuard(Arc<AtomicUsize>);
        impl Drop for ZipJobGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _zip_guard = ZipJobGuard(Arc::clone(&self.zip_jobs_in_flight));
        let client = self.transfer_http_client();
        // Extracted entries carry Mark-of-the-Web like a regular download of the same URL.
        let write_motw = self
            .state
            .lock()
            .map(|g| g.write_zone_identifier)
            .unwrap_or(true);
        let referrer = headers
            .get(REFERER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let zone = write_motw.then(|| ZoneMark {
            referrer,
            host_url: Some(url.to_string()),
        });
        let destination = ExtractDestination {
            root: &dest_root,
            zone: zone.as_ref(),
        };
        remote_zip::extract_entries(
            &client,
            url,
            headers,
            entries,
            destination,
            validator,
            cancel,
        )
        .await
        // LG-009: see 'inspect_remote_zip'.
        .map_err(|err| redact_log_text(&err.to_string()))
    }

    /// Returns a completed item matching `url` whose destination file still exists on disk.
    pub fn find_existing_completed(&self, url: &str) -> Option<DownloadItem> {
        // AIO P3-7: compare the shared canonical form so a fragment, default port or legacy
        // non-canonical stored URL does not make the same resource look new.
        let normalized = canonical_url(url)?;
        // WHY: `is_file()` is disk I/O; collect the matches under the lock and probe the
        // filesystem only after the guard is dropped (this runs on the UI thread).
        let candidates: Vec<DownloadItem> = {
            let guard = self.state.lock().ok()?;
            guard
                .items
                .iter()
                .filter(|item| {
                    matches!(
                        item.status,
                        DownloadStatus::Finalizing | DownloadStatus::Completed
                    ) && (item.url == normalized
                        || canonical_url(&item.url).as_deref() == Some(normalized.as_str()))
                })
                .map(|i| (**i).clone())
                .collect()
        };
        candidates
            .into_iter()
            .find(|item| item.target_path.is_file())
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

    pub(in crate::core) fn record_host_throttle(&self, url: &str, cap_segments: u8) {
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

    /// Live (lock-read) unfinished-work check for the power-action
    /// revalidation: the published snapshot can lag an activation that
    /// happened after the last publish.
    pub fn has_unfinished_work(&self) -> bool {
        if self.zip_jobs_in_flight.load(Ordering::SeqCst) > 0 {
            return true;
        }
        match self.state.lock() {
            Ok(guard) => {
                !guard.active.is_empty()
                    || guard.items.iter().any(|i| {
                        matches!(
                            i.status,
                            DownloadStatus::Queued
                                | DownloadStatus::Probing
                                | DownloadStatus::Downloading
                                | DownloadStatus::Finalizing
                        )
                    })
            }
            // Poisoned lock: fail safe toward "busy" so a power action is
            // postponed rather than firing into possibly-active work.
            Err(_) => true,
        }
    }

    pub fn set_speed_limit(&self, bytes_per_sec: u64) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        self.throttle.set_limit_bps(bytes_per_sec);
        self.publish_snapshot();
    }

    pub fn set_organize_by_file_type(&self, enabled: bool) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            guard.organize_by_file_type = enabled;
        }
    }

    pub fn update_settings(
        self: &Arc<Self>,
        max_concurrent: usize,
        segments_per_download: u8,
        download_dir: PathBuf,
    ) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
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
        self.add_download_inner(req, None)
    }

    fn add_download_inner(
        self: &Arc<Self>,
        req: AddDownloadRequest,
        reserved_in: Option<&mut HashSet<String>>,
    ) -> Result<DownloadId, EngineError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(EngineError::ShuttingDown);
        }
        if self.power_firing.load(Ordering::SeqCst) {
            return Err(EngineError::PowerActionFiring);
        }
        if let Some(message) = self.proxy_config_error() {
            return Err(EngineError::ProxyInvalid(message));
        }
        let mut parsed =
            Url::parse(req.url.trim()).map_err(|e| EngineError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::UnsupportedScheme);
        }
        // LG-019: credentials in URL userinfo move to a memory-only Authorization header;
        // the persisted URL never carries them.
        let url_auth_header = strip_url_userinfo(&mut parsed);
        let had_url_auth = url_auth_header.is_some();
        // AIO P3-7: the fragment is never sent on the wire; dropping it at ingestion keeps the
        // stored URL identical to the form `find_existing_completed` compares against.
        parsed.set_fragment(None);

        let initial_name = resolve_filename(None, parsed.as_str(), req.filename.as_deref());
        let poisoned = || EngineError::Io(std::io::Error::other("engine state mutex poisoned"));
        // Name deduplication probes the disk, so it runs outside the state lock: snapshot the
        // reserved names, probe, then commit only if the name is still free.
        // Batch callers pass their reserved set in (built once, maintained
        // per successful insert below), so a 200-item batch does not rebuild
        // it per item; the under-lock recheck against the real items stays
        // authoritative either way.
        let mut owned_reserved: HashSet<String> = HashSet::new();
        let mut reserved_built = reserved_in.is_some();
        let reserved: &mut HashSet<String> = match reserved_in {
            Some(r) => r,
            None => &mut owned_reserved,
        };
        let (mut guard, target_path) = loop {
            let dir = {
                let guard = self.state.lock().map_err(|_| poisoned())?;
                if !reserved_built {
                    *reserved = guard
                        .items
                        .iter()
                        .map(|i| i.target_path.to_string_lossy().to_lowercase())
                        .collect();
                    reserved_built = true;
                }
                new_download_dir(&guard, req.target_dir.as_deref(), &parsed, &initial_name)
            };
            let candidate = deduplicate_path_avoiding(&dir, &initial_name, reserved);
            let key = candidate.to_string_lossy().to_lowercase();
            let guard = self.state.lock().map_err(|_| poisoned())?;
            if !guard
                .items
                .iter()
                .any(|i| i.target_path.to_string_lossy().to_lowercase() == key)
            {
                reserved.insert(key);
                break (guard, candidate);
            }
            *reserved = guard
                .items
                .iter()
                .map(|i| i.target_path.to_string_lossy().to_lowercase())
                .collect();
        };
        if guard.next_id == u64::MAX && guard.items.iter().any(|i| i.id.0 == u64::MAX) {
            return Err(EngineError::IdSpaceExhausted);
        }
        let id = DownloadId(guard.next_id);
        guard.next_id = guard.next_id.saturating_add(1);
        let filename = target_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(initial_name);
        let part_path = part_path_for(&target_path);
        let meta_path = meta_path_for(&target_path);

        let cookies = req
            .cookies
            .filter(|s| !s.trim().is_empty() && header_value_is_valid(s));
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
            referrer: req
                .referrer
                .filter(|s| !s.trim().is_empty() && header_value_is_valid(s))
                .map(|value| strip_url_userinfo_str(&value)),
            user_agent: req
                .user_agent
                .filter(|s| !s.trim().is_empty() && header_value_is_valid(s)),
            cookies,
            had_cookies,
            url_auth_header,
            had_url_auth,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: unix_now(),
            segment_progress: Vec::new(),
            expected_sha256,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
        };

        // Commit-point recheck: the entry check raced disk probes (and a
        // possible 15 s IPC gate timeout at quit) before this lock.
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(EngineError::ShuttingDown);
        }
        if self.power_firing.load(Ordering::SeqCst) {
            return Err(EngineError::PowerActionFiring);
        }
        let item_cap = guard.item_cap;
        guard.prune_oldest_terminal_for_capacity(item_cap)?;
        Arc::make_mut(&mut guard.items).push_front(Arc::new(item));
        guard.ids_revision = guard.ids_revision.wrapping_add(1);
        drop(guard);

        self.request_persist_state();
        self.publish_snapshot();
        self.schedule_queue();
        Ok(id)
    }

    pub fn pause(self: &Arc<Self>, id: DownloadId) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if let Some(ctrl) = guard.active.get_mut(&id) {
                ctrl.resume_after_stop = false;
                let _ = ctrl.cancel_tx.send_replace(StopReason::Pause);
            } else if let Some(item) = guard.item_mut(id)
                && matches!(item.status, DownloadStatus::Queued)
            {
                item.status = DownloadStatus::Paused;
                item.speed_bps = 0;
                item.eta_secs = None;
                changed = true;
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    /// Aborts the SHA-256 / auto-extract steps of a 'Finalizing' row; the finished file
    /// stays and the row completes without them. A no-op for rows that are not finalizing,
    /// so a transfer can never be stopped through this path (LG-001/LG-005).
    pub fn cancel_post_processing(self: &Arc<Self>, id: DownloadId) {
        if let Ok(mut guard) = self.state.lock() {
            let is_finalizing = guard
                .items
                .iter()
                .any(|i| i.id == id && matches!(i.status, DownloadStatus::Finalizing));
            if is_finalizing && let Some(ctrl) = guard.active.get_mut(&id) {
                ctrl.resume_after_stop = false;
                let _ = ctrl
                    .cancel_tx
                    .send_replace(StopReason::CancelPostProcessing);
            }
        }
    }

    pub fn resume(self: &Arc<Self>, id: DownloadId) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
            if let Some(ctrl) = guard.active.get_mut(&id) {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            } else if let Some(item) = guard.item_mut(id)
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
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    /// Immediately starts a queued, paused, or failed download, bypassing `max_concurrent`.
    pub fn start_now(self: &Arc<Self>, id: DownloadId) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if self.proxy_config_error().is_some() {
            return;
        }
        let mut spawned = None;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
            if let Some(ctrl) = guard.active.get_mut(&id) {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            } else if !guard.relinking.contains(&id)
                && let Some(idx) = guard.items.iter().position(|i| i.id == id)
                && matches!(
                    guard.items[idx].status,
                    DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed { .. }
                )
            {
                {
                    let items = Arc::make_mut(&mut guard.items);
                    let item = Arc::make_mut(&mut items[idx]);
                    item.speed_bps = 0;
                    item.eta_secs = None;
                }
                spawned = Some(Self::activate_item(&mut guard, &self.host_caps, idx));
            }
        }

        if let Some((item, segments, cancel_rx, live_bytes)) = spawned {
            self.request_persist_state();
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
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return false;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return false;
            }
            if let Some(item) = guard.item_mut(id)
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
        }
        if changed {
            self.request_persist_state();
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
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(EngineError::ShuttingDown);
        }
        if self.power_firing.load(Ordering::SeqCst) {
            return Err(EngineError::PowerActionFiring);
        }
        let mut parsed =
            Url::parse(new_url.trim()).map_err(|e| EngineError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::UnsupportedScheme);
        }
        // LG-019: the new URL's userinfo becomes the memory-only Authorization header.
        let next_auth_header = strip_url_userinfo(&mut parsed);
        // AIO P3-7: keep the stored form fragment-free, like ingestion.
        parsed.set_fragment(None);
        let next_url = parsed.to_string();
        let next_origin = parsed.origin();

        let (
            meta_path,
            previous_url,
            previous_cookies,
            previous_had_cookies,
            previous_auth_header,
            previous_had_url_auth,
        ) = {
            let mut guard = self.state.lock().map_err(|_| EngineError::NotFound(id))?;
            if guard.active.contains_key(&id) {
                return Err(EngineError::InvalidUrl(
                    "pause the download before updating its URL".to_string(),
                ));
            }
            if guard.relinking.contains(&id) {
                return Err(EngineError::InvalidUrl(
                    "the URL of this download is already being updated".to_string(),
                ));
            }
            let Some(item) = guard.item_mut(id) else {
                return Err(EngineError::NotFound(id));
            };
            if item.status.is_terminal() {
                return Err(EngineError::InvalidUrl(
                    "completed downloads cannot change URL".to_string(),
                ));
            }
            let previous_url = item.url.clone();
            let previous_cookies = item.cookies.clone();
            let previous_had_cookies = item.had_cookies;
            let previous_auth_header = item.url_auth_header.clone();
            let previous_had_url_auth = item.had_url_auth;
            let origin_changed = Url::parse(&item.url)
                .map(|old| old.origin() != next_origin)
                .unwrap_or(true);
            item.url = next_url.clone();
            // Cookies were collected for the old origin. Never carry them across an origin
            // change; a caller that has fresh cookies for the new origin may supply them below.
            if origin_changed {
                item.cookies = None;
            }
            if let Some(c) =
                new_cookies.filter(|s| !s.trim().is_empty() && header_value_is_valid(s))
            {
                item.cookies = Some(c);
            }
            // Not startable until the resume metadata carries the new URL as well; a task
            // started in between would treat the partial data as foreign and delete it.
            item.status = DownloadStatus::Paused;
            item.speed_bps = 0;
            item.eta_secs = None;
            item.had_cookies = item.cookies.is_some();
            item.url_auth_header = next_auth_header.clone();
            item.had_url_auth = next_auth_header.is_some();
            let meta_path = item.meta_path.clone();
            guard.relinking.insert(id);
            (
                meta_path,
                previous_url,
                previous_cookies,
                previous_had_cookies,
                previous_auth_header,
                previous_had_url_auth,
            )
        };

        let meta_saved = if let Some(mut meta) = load_part_meta(&meta_path) {
            meta.url = next_url.clone();
            #[cfg(test)]
            {
                !self.fail_meta_save.swap(false, Ordering::SeqCst)
                    && save_part_meta(&meta_path, &meta)
            }
            #[cfg(not(test))]
            {
                save_part_meta(&meta_path, &meta)
            }
        } else {
            true
        };

        if !meta_saved {
            // The `.meta` still names the old URL. Restoring the row (instead of queueing it)
            // keeps the next start from deleting the valid partial data.
            if let Ok(mut guard) = self.state.lock() {
                guard.relinking.remove(&id);
                if let Some(item) = guard.item_mut(id) {
                    item.url = previous_url;
                    item.cookies = previous_cookies;
                    item.had_cookies = previous_had_cookies;
                    item.url_auth_header = previous_auth_header;
                    item.had_url_auth = previous_had_url_auth;
                    item.status = DownloadStatus::Paused;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                }
            }
            self.publish_snapshot();
            return Err(EngineError::Io(std::io::Error::other(format!(
                "could not persist resume metadata for download {id:?}"
            ))));
        }

        let mut orphaned_meta = false;
        let mut gate_err: Option<EngineError> = None;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) {
                gate_err = Some(EngineError::ShuttingDown);
            } else if self.power_firing.load(Ordering::SeqCst) {
                gate_err = Some(EngineError::PowerActionFiring);
            } else {
                // Cleared only on the success path here; the gate-error
                // rollback below clears it after restoring, so start_now
                // cannot race the rollback with the new URL.
                guard.relinking.remove(&id);
                let found = guard.item_mut(id);
                if let Some(item) = found {
                    if matches!(item.status, DownloadStatus::Paused) {
                        item.status = DownloadStatus::Queued;
                    }
                } else {
                    orphaned_meta = true;
                }
            }
        }
        if let Some(err) = gate_err {
            // The meta already carries the new URL; an `Err` return must
            // mean "nothing changed", so write the previous URL back
            // (outside the state lock, like the forward save above) —
            // UNLESS the final flush already persisted the new pair, in
            // which case rolling the meta back alone would create the
            // mismatch the next start discards the part for.
            if !self.final_flush_done.load(Ordering::SeqCst) {
                if let Some(mut meta) = load_part_meta(&meta_path) {
                    meta.url = previous_url.clone();
                    let _ = save_part_meta(&meta_path, &meta);
                }
                if let Ok(mut guard) = self.state.lock()
                    && let Some(item) = guard.item_mut(id)
                {
                    item.url = previous_url;
                    item.cookies = previous_cookies;
                    item.had_cookies = previous_had_cookies;
                    item.url_auth_header = previous_auth_header;
                    item.had_url_auth = previous_had_url_auth;
                    item.status = DownloadStatus::Paused;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                }
            }
            if let Ok(mut guard) = self.state.lock() {
                guard.relinking.remove(&id);
            }
            self.request_persist_state();
            self.publish_snapshot();
            return Err(err);
        }
        if orphaned_meta {
            // A `cancel_remove` raced with the meta rewrite. Do not leave the freshly updated
            // `.leanget.meta` behind for a row that no longer exists. WHY: `remove_file` is disk
            // I/O; the callers are GPUI handlers, so run it on the blocking pool and never make
            // them wait (tracked deletion job, same pattern as `cancel_remove`).
            self.spawn_tracked_deletions(vec![meta_path]);
        }

        self.request_persist_state();
        self.publish_snapshot();
        self.schedule_queue();
        Ok(())
    }

    /// Replaces the URL on an inactive, non-completed download (e.g. an expired signed link) and
    /// queues it to resume against any existing `.part`/`.meta` data.
    pub fn update_url(
        self: &Arc<Self>,
        id: DownloadId,
        new_url: String,
    ) -> Result<(), EngineError> {
        self.replace_url_and_cookies(id, new_url, None)
    }

    /// Validates that a probed relink target supports byte-range resumption and matches the
    /// expected file size before resuming against existing partial data.
    pub(in crate::core) fn validate_relink_probe(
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
                let _ = ctrl.cancel_tx.send_replace(StopReason::Pause);
            }
            for row in Arc::make_mut(&mut guard.items).iter_mut() {
                if matches!(row.status, DownloadStatus::Queued) {
                    let item = Arc::make_mut(row);
                    item.status = DownloadStatus::Paused;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
        }
    }

    /// Re-queues every failed download so the user can retry them in one click.
    pub fn retry_failed(self: &Arc<Self>) -> usize {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return 0;
        }
        let mut count = 0usize;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return 0;
            }
            for row in Arc::make_mut(&mut guard.items).iter_mut() {
                if matches!(row.status, DownloadStatus::Failed { .. }) {
                    let item = Arc::make_mut(row);
                    item.status = DownloadStatus::Queued;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    count += 1;
                }
            }
        }
        if count > 0 {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
        count
    }

    pub fn resume_all(self: &Arc<Self>) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
            for ctrl in guard.active.values_mut() {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            }
            for row in Arc::make_mut(&mut guard.items).iter_mut() {
                if matches!(
                    row.status,
                    DownloadStatus::Paused | DownloadStatus::Failed { .. }
                ) {
                    let item = Arc::make_mut(row);
                    item.status = DownloadStatus::Queued;
                    changed = true;
                }
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    pub fn cancel_remove(self: &Arc<Self>, id: DownloadId, delete_completed_file: bool) {
        // After the final flush a removal would be both unpersisted
        // (the row resurrects next start) and file-deleting behind the
        // successor's back — refuse during teardown/power firing.
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        let (removed, was_active) = if let Ok(mut guard) = self.state.lock() {
            // Under-lock recheck (blocked-on-lock across teardown): the
            // entry gate alone misses a claim that landed while waiting.
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            let was_active = if let Some(ctrl) = guard.active.get_mut(&id) {
                ctrl.resume_after_stop = false;
                ctrl.delete_target_on_remove = delete_completed_file;
                let _ = ctrl.cancel_tx.send_replace(StopReason::CancelRemove);
                true
            } else {
                false
            };
            let removed = guard.items.iter().position(|i| i.id == id).and_then(|pos| {
                guard.ids_revision = guard.ids_revision.wrapping_add(1);
                Arc::make_mut(&mut guard.items).remove(pos)
            });
            (removed, was_active)
        } else {
            (None, false)
        };

        if let Some(item) = removed {
            // Active tasks clean up `.part`/`.meta` after dropping `shared_file` to avoid sharing violations.
            if !was_active {
                let mut stale = vec![
                    item.part_path.clone(),
                    item.meta_path.clone(),
                    DownloadEngine::claim_marker_for(&item.target_path),
                ];
                if delete_completed_file && item.status.is_terminal() {
                    stale.push(item.target_path.clone());
                }
                // WHY: the callers are GPUI handlers; `remove_file` on a slow or network volume
                // must not freeze the UI thread. Best-effort on the blocking pool, in the same
                // order as the former synchronous cleanup (part, meta, target); tracked so
                // quit waits boundedly instead of letting a late delete hit a successor's file.
                self.spawn_tracked_deletions(stale);
            }
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    pub fn clear_completed(self: &Arc<Self>) {
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            let state = &mut *guard;
            let before = state.items.len();
            let items = Arc::make_mut(&mut state.items);
            // Defensive: a row whose task is still registered is never cleared.
            items.retain(|item| !item.status.is_terminal() || state.active.contains_key(&item.id));
            changed = items.len() != before;
            if changed {
                guard.ids_revision = guard.ids_revision.wrapping_add(1);
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
        }
    }

    fn activate_item(
        guard: &mut EngineState,
        host_caps: &Mutex<HashMap<String, (u8, Instant)>>,
        idx: usize,
    ) -> (
        DownloadItem,
        u8,
        watch::Receiver<StopReason>,
        Arc<AtomicU64>,
    ) {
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
        let items = Arc::make_mut(&mut guard.items);
        let id = items[idx].id;
        let initial_bytes = items[idx].downloaded_bytes;
        let row = Arc::make_mut(&mut items[idx]);
        row.status = DownloadStatus::Probing;
        let item = row.clone();
        let (cancel_rx, live_bytes) = Self::register_task(guard, id, initial_bytes);
        (item, segments, cancel_rx, live_bytes)
    }

    /// Schedules queued downloads up to `max_concurrent` and ensures the 20 Hz snapshot ticker runs.
    pub(in crate::core) fn schedule_queue(self: &Arc<Self>) {
        // During batch intake the caller schedules once after releasing the
        // publish hold; re-scanning the whole queue per batch item is O(n²).
        if self.publish_hold.load(Ordering::SeqCst) > 0 {
            return;
        }
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if self.proxy_config_error().is_some() {
            return;
        }
        let to_start: Vec<(
            DownloadItem,
            u8,
            watch::Receiver<StopReason>,
            Arc<AtomicU64>,
        )> = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            // Re-check under the lock: the entry check above races claims made
            // while this thread waited for the lock (power gate / shutdown).
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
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
                    && !guard.relinking.contains(&pid)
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
                        && !guard.relinking.contains(&item.id)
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
                let mut interval =
                    tokio::time::interval(Duration::from_millis(SNAPSHOT_INTERVAL_MS));
                // After a stall (blocked disk, sleep/resume) `Burst` would fire every missed tick
                // back-to-back, cloning the whole item list dozens of times in a row. Delay keeps
                // the 20 Hz cadence without the catch-up storm.
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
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
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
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
        // Index the active updates once, then apply them in a single pass over the rows instead
        // of an O(active × items) `find` per active download every 50 ms. The scratch map is
        // taken out of the state (the state lock above already excludes other samplers) and
        // stored back cleared below, so its allocation survives across ticks.
        let mut updates = std::mem::take(&mut guard.sample_updates);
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
                ctrl.eta_speed = ema_step(ctrl.eta_speed, instant_bps, elapsed, ETA_SPEED_TAU_SECS);
                ctrl.eta_warm_secs += elapsed;
                ctrl.last_sample_bytes = current;
                ctrl.last_sample_at = now;
            }
            updates.insert(
                *id,
                (
                    current,
                    ctrl.smoothed_speed.max(0.0) as u64,
                    ctrl.eta_speed.max(0.0) as u64,
                ),
            );
        }

        let state = &mut *guard;
        // Destructure so the active controls can be consulted while a row is
        // mutably borrowed: items/active/stats/scratch are disjoint fields.
        let EngineState {
            items: items_arc,
            active,
            stats,
            sample_updates: scratch,
            ..
        } = state;
        // P-09: when every active row is Finalizing (skipped below), nothing would change:
        // skip the copy-on-write spine clone entirely and just return the scratch map.
        let any_mutable = items_arc.iter().any(|row| {
            updates.contains_key(&row.id) && !matches!(row.status, DownloadStatus::Finalizing)
        });
        if !any_mutable {
            updates.clear();
            *scratch = updates;
            return true;
        }
        let mut total_sample_speed = 0u64;
        let items = Arc::make_mut(items_arc);
        for row in items.iter_mut() {
            // Active rows usually sit near the front; stop once every active id was applied
            // instead of walking the whole history (P-09).
            if updates.is_empty() {
                break;
            }
            let Some((downloaded, speed_bps, eta_bps)) = updates.remove(&row.id) else {
                continue;
            };
            // Nothing is transferred any more; a decaying speed average must not show up.
            // This gate stays before `Arc::make_mut(row)`, exactly as before: a
            // Finalizing row keeps its downloaded/speed/segment_progress untouched
            // and adds nothing to `total_sample_speed`.
            if matches!(row.status, DownloadStatus::Finalizing) {
                continue;
            }
            // Only the actively-updated row is cloned in full; every other
            // row keeps its shared allocation (LG-005).
            let item = Arc::make_mut(row);
            total_sample_speed = total_sample_speed.saturating_add(speed_bps);
            item.downloaded_bytes = downloaded;
            item.speed_bps = speed_bps;
            // Reuse the row's own segment_progress buffer (clear+extend) instead
            // of collecting a fresh Vec<f32> per active row per tick: the old
            // collect allocated once per active row per tick and the assignment
            // dropped the row's previous buffer. Same fraction values (zero
            // length counts as complete; a poisoned/missing counter list now
            // clears, matching the previous empty-vec assignment).
            item.segment_progress.clear();
            if let Some(ctrl) = active.get(&item.id)
                && let Ok(segs) = ctrl.segment_counters.lock()
            {
                item.segment_progress.extend(segs.iter().map(|(c, len)| {
                    let total = len.load(Ordering::Relaxed);
                    if total == 0 {
                        1.0
                    } else {
                        (c.load(Ordering::Relaxed) as f64 / total as f64).clamp(0.0, 1.0) as f32
                    }
                }));
            }
            item.eta_secs = match (item.total_bytes, active.get_mut(&item.id)) {
                (Some(total), Some(ctrl)) => stable_eta_secs(ctrl, total, downloaded, eta_bps, now),
                _ => None,
            };
        }
        stats.peak_speed_bps = stats.peak_speed_bps.max(total_sample_speed);
        // Entries for active ids without a row were never removed above; clear
        // (keeping the capacity) so no stale update can land on a later tick.
        updates.clear();
        *scratch = updates;
        true
    }

    /// Batch intake with coalesced publishing (see `publish_hold`).
    pub fn add_downloads_batch(
        self: &Arc<Self>,
        requests: Vec<AddDownloadRequest>,
    ) -> (usize, Option<String>, Option<String>) {
        let results = self.add_downloads_batch_detailed(requests);
        let mut added = 0usize;
        let mut first_url = None;
        let mut first_err = None;
        for (url, result) in results {
            match result {
                Ok(()) => {
                    if first_url.is_none() {
                        first_url = Some(url);
                    }
                    added += 1;
                }
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err.to_string());
                    }
                }
            }
        }
        (added, first_url, first_err)
    }

    /// Batch intake with per-URL results (UI paste path): one reserved-name
    /// set and one publish for the whole batch, but every URL keeps its own
    /// outcome so failures can be shown/retried individually.
    pub fn add_downloads_batch_detailed(
        self: &Arc<Self>,
        requests: Vec<AddDownloadRequest>,
    ) -> Vec<(String, Result<(), EngineError>)> {
        self.publish_hold.fetch_add(1, Ordering::SeqCst);
        let mut reserved: HashSet<String> = match self.state.lock() {
            Ok(guard) => guard
                .items
                .iter()
                .map(|i| i.target_path.to_string_lossy().to_lowercase())
                .collect(),
            Err(_) => HashSet::new(),
        };
        let mut results = Vec::with_capacity(requests.len());
        for req in requests {
            let url = req.url.clone();
            let result = self
                .add_download_inner(req, Some(&mut reserved))
                .map(|_| ());
            results.push((url, result));
        }
        self.publish_hold.fetch_sub(1, Ordering::SeqCst);
        self.publish_snapshot();
        self.schedule_queue();
        results
    }

    pub(in crate::core) fn publish_snapshot(&self) {
        if self.publish_hold.load(Ordering::SeqCst) > 0 {
            return;
        }
        let Ok(guard) = self.state.lock() else {
            return;
        };
        let snap = build_snapshot(&guard, self.throttle.limit_bps());
        self.snapshot_tx.send_replace(snap);
    }

    /// Writes immediately on the calling thread (startup).
    pub(in crate::core) fn persist_state(&self) {
        // The resume thread runs detached after its bounded quit-join; once
        // the final flush latch is set it must not write a stale snapshot
        // over a successor's file.
        if self.final_flush_done.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.state_persister.persist_now();
    }

    /// Critical transitions (completion/finalization) still write immediately, on the blocking
    /// pool so the 2-worker network runtime keeps servicing other bodies.
    pub(in crate::core) async fn persist_state_off_runtime(&self) {
        // Increment first, then re-check the latch: a job that increments
        // before the latch check is either waited out by quit or skips
        // spawning here — never spawned unseen after the flush.
        self.persist_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        if self.final_flush_done.load(Ordering::SeqCst) {
            self.persist_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        let job = self.state_persister.persist_job();
        let counter = Arc::clone(&self.persist_jobs_in_flight);
        let _ = tokio::task::spawn_blocking(move || {
            struct Decrement(Arc<AtomicUsize>);
            impl Drop for Decrement {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _guard = Decrement(counter);
            let _ = job();
        })
        .await;
    }

    /// Bounded quit wait for off-runtime persist jobs, called while this
    /// process still owns the IPC pipe (same successor protection as
    /// `wait_for_state_writer`): a job still writing must not rename its
    /// snapshot over a successor instance's newer state file.
    /// Marks quit intake closed (see `shutting_down`); called before the
    /// pause/flush sequence so every activation path observes it.
    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// Claim the power-action intake gate (see `power_firing`).
    pub fn try_begin_power_action(&self) -> bool {
        if self.shutting_down.load(Ordering::SeqCst) {
            return false;
        }
        self.power_firing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn end_power_action(&self) {
        self.power_firing.store(false, Ordering::SeqCst);
    }

    /// Runs best-effort file deletions on the blocking pool, counted so the
    /// quit path can wait boundedly for them (see `deletion_jobs_in_flight`).
    fn spawn_tracked_deletions(&self, paths: Vec<std::path::PathBuf>) {
        // Mirror the persist latch: after the final flush a deletion job
        // must not spawn unseen past quit's bounded wait.
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        if self.final_flush_done.load(Ordering::SeqCst) {
            self.deletion_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        let counter = Arc::clone(&self.deletion_jobs_in_flight);
        self.runtime.spawn_blocking(move || {
            struct Decrement(Arc<AtomicUsize>);
            impl Drop for Decrement {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _dec = Decrement(counter);
            for path in paths {
                let _ = fs::remove_file(path);
            }
        });
    }

    /// Bounded wait for tracked deletion jobs (quit path, before pipe release).
    /// Bounded wait for in-flight Remote-ZIP inspect/extract jobs (quit path).
    pub fn wait_for_zip_jobs(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.zip_jobs_in_flight.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    pub fn wait_for_deletion_jobs(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.deletion_jobs_in_flight.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    pub fn wait_for_persist_jobs(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.persist_jobs_in_flight.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// UI-triggered mutations mark the state dirty; the worker debounces and coalesces writes.
    pub(in crate::core) fn request_persist_state(&self) {
        if self.final_flush_done.load(Ordering::SeqCst) {
            return;
        }
        self.state_persister.mark_dirty();
    }

    /// Writes the latest state immediately; used on shutdown.
    pub fn flush_state(&self) -> Result<(), String> {
        // Latch first: jobs starting after this point no-op instead of
        // renaming a stale snapshot over a successor instance's file.
        self.final_flush_done.store(true, Ordering::SeqCst);
        self.state_persister.flush()
    }

    /// Bounded quit wait for the detached state writer (LG-025), called while this process
    /// still owns the IPC pipe so no older snapshot can land after a successor writes.
    pub fn wait_for_state_writer(&self, timeout: Duration) -> bool {
        self.state_persister.shutdown_bounded(timeout)
    }

    /// Best-effort sweep of crashed finalization (`*.leanget.claim`) and Remote-ZIP
    /// (`<name>.tmp.<pid>.<seq>`) leftovers in the download folder (P3-4). Only the
    /// single-instance primary calls this; the scan runs on the blocking pool.
    pub fn sweep_stale_download_artifacts(self: &Arc<Self>) {
        let dir = match self.state.lock() {
            Ok(guard) => guard.download_dir.clone(),
            Err(_) => return,
        };
        // Same latch discipline as spawn_tracked_deletions: increment first,
        // then skip the spawn once the final flush has happened.
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        if self.final_flush_done.load(Ordering::SeqCst) {
            self.deletion_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        let counter = Arc::clone(&self.deletion_jobs_in_flight);
        self.runtime.spawn_blocking(move || {
            struct Decrement(Arc<AtomicUsize>);
            impl Drop for Decrement {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _dec = Decrement(counter);
            crate::core::task::sweep_stale_download_artifacts(&dir);
        });
    }
}

/// Folder for a new download: the caller's, else a matching site rule's subfolder, else the
/// file-type category, else the download folder.
fn new_download_dir(
    state: &EngineState,
    requested: Option<&Path>,
    url: &Url,
    name: &str,
) -> PathBuf {
    if let Some(dir) = requested {
        return dir.to_path_buf();
    }
    let base = state.download_dir.clone();
    if let Some(sub) = matching_site_rule(&state.site_rules, url)
        .and_then(|r| r.subfolder.as_deref())
        .and_then(site_rule_subfolder_path)
    {
        base.join(sub)
    } else if state.organize_by_file_type
        && let Some(sub) = category_subfolder_for(name)
    {
        base.join(sub)
    } else {
        base
    }
}

/// RB-39: a configured site-rule subfolder may be nested (`Work/Invoices`). Split it into
/// safe components instead of collapsing it to its last path segment. Absolute/drive
/// components and `..` are rejected; every component goes through the Windows filename
/// sanitizer; depth is capped so a hostile state file cannot build a deep tree.
fn site_rule_subfolder_path(sub: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    let mut depth = 0usize;
    for part in sub.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return None;
        }
        let safe = sanitize_windows_filename(part);
        if safe.is_empty() {
            continue;
        }
        path.push(safe);
        depth += 1;
        if depth > 8 {
            return None;
        }
    }
    (depth > 0).then_some(path)
}

fn build_snapshot(state: &EngineState, speed_limit_bps: u64) -> EngineSnapshot {
    let mut total_speed_bps = 0u64;
    let mut active_count = 0usize;
    let mut active_speeds: Vec<(DownloadId, u64)> = Vec::new();
    let mut active_eta_max: Option<u64> = None;
    let mut sum_downloaded = 0u64;
    let mut sum_total = 0u64;
    let mut any_paused = false;
    let mut any_running = false;
    let mut has_error = false;
    let mut has_completed = false;
    let mut has_queued = false;

    for item in state.items.iter() {
        if item.status.is_active() {
            active_count += 1;
            any_running = true;
            active_speeds.push((item.id, item.speed_bps));
            total_speed_bps = total_speed_bps.saturating_add(item.speed_bps);
            if let Some(eta) = item.eta_secs {
                active_eta_max = Some(active_eta_max.map_or(eta, |m| m.max(eta)));
            }
            if let Some(total) = item.total_bytes {
                sum_total = sum_total.saturating_add(total);
                sum_downloaded = sum_downloaded.saturating_add(item.downloaded_bytes.min(total));
            }
        } else if matches!(item.status, DownloadStatus::Paused) {
            any_paused = true;
        } else if matches!(item.status, DownloadStatus::Failed { .. }) {
            has_error = true;
        } else if matches!(item.status, DownloadStatus::Completed) {
            has_completed = true;
        } else if matches!(item.status, DownloadStatus::Queued) {
            has_queued = true;
        }
    }

    let schedule_waiting = has_queued
        && state.schedule.enabled
        && state.schedule.queue_only_in_window
        && !state
            .schedule
            .is_active_at_hour(win32_window::current_local_hour());

    let aggregate_progress = if sum_total > 0 {
        Some((sum_downloaded as f64 / sum_total as f64).clamp(0.0, 1.0) as f32)
    } else {
        None
    };

    EngineSnapshot {
        items: Arc::clone(&state.items),
        total_speed_bps,
        active_count,
        active_speeds,
        active_eta_max,
        running_tasks: state.active.len(),
        aggregate_progress,
        speed_limit_bps,
        all_paused: !any_running && any_paused,
        has_error,
        has_completed,
        has_queued,
        schedule_waiting,
        schedule_start_hour: state.schedule.start_hour,
        ids_revision: state.ids_revision,
        stats: state.stats,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;

    /// Measurement harness (AR-038, LG-005): times one 20 Hz tick
    /// (`sample_active_progress` with active rows + `publish_snapshot`) while
    /// a published snapshot is retained. Rows are `Arc`-shared, so the tick
    /// copies only the deque spine plus the few active rows.
    /// Run with: cargo test --release --lib measure_publish_snapshot_cost -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "measurement harness; run with --ignored --nocapture"]
    async fn measure_publish_snapshot_cost() {
        let dir = fresh_dir("tick_measure");
        for count in [100usize, 1_000, 5_000] {
            let items: Vec<DownloadItem> = (0..count)
                .map(|i| DownloadItem {
                    id: DownloadId(i as u64 + 1),
                    url: format!("https://example.com/files/item-{i}.bin?token=abc123"),
                    filename: format!("item-{i}.bin"),
                    target_path: dir.join(format!("item-{i}.bin")),
                    part_path: dir.join(format!("item-{i}.bin.leanget.part")),
                    meta_path: dir.join(format!("item-{i}.bin.leanget.meta")),
                    status: DownloadStatus::Paused,
                    total_bytes: Some(1_000_000),
                    downloaded_bytes: i as u64 * 10,
                    speed_bps: 0,
                    eta_secs: None,
                    supports_ranges: true,
                    etag: Some(format!("\"etag-{i}\"")),
                    last_modified: None,
                    referrer: Some("https://example.com/page".into()),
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
                })
                .collect();
            let persisted = PersistedState {
                items,
                ..Default::default()
            };
            let engine = DownloadEngine::new(
                tokio::runtime::Handle::current(),
                &test_config(&dir),
                persisted,
                dir.join("state.toml"),
            )
            .expect("engine");
            engine.publish_snapshot();
            // A held subscriber snapshot keeps the rows' Arc refcount >= 2,
            // like the real UI/tray subscribers on the 20 Hz tick.
            let _held_snapshot = engine.snapshot();
            let live_handles: Vec<Arc<AtomicU64>> = {
                // Two active downloading rows: the sample path must touch
                // only these rows in full, never the paused history.
                let mut guard = engine.state.lock().expect("state lock");
                let mut handles = Vec::new();
                for id in 1..=2.min(count) {
                    let mut ctrl = test_control();
                    let live = Arc::new(AtomicU64::new(4_096));
                    ctrl.live_bytes = Arc::clone(&live);
                    ctrl.last_sample_bytes = 0;
                    ctrl.last_sample_at = std::time::Instant::now() - Duration::from_secs(1);
                    guard.active.insert(DownloadId(id as u64), ctrl);
                    handles.push(live);
                }
                handles
            };
            let start = std::time::Instant::now();
            for _ in 0..200 {
                for live in &live_handles {
                    live.fetch_add(4_096, Ordering::Relaxed);
                }
                engine.sample_active_progress();
                engine.publish_snapshot();
            }
            let elapsed = start.elapsed();
            eprintln!(
                "tick(sample+publish) rows={count} avg={:?} per tick (200 ticks in {:?})",
                elapsed / 200,
                elapsed
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn add_during_power_action_is_refused_without_a_row() {
        // AR-049: while a power action is firing (countdown claimed), a new
        // download is refused outright - no row, no started work. Once the
        // countdown clears, the same add goes through.
        let dir = fresh_dir("power_add_gate");
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        engine.power_firing.store(true, Ordering::SeqCst);
        let err = engine
            .add_download(AddDownloadRequest {
                url: "http://127.0.0.1:1/a.bin".to_string(),
                ..Default::default()
            })
            .expect_err("add must be refused while power fires");
        assert!(matches!(err, EngineError::PowerActionFiring), "{err:?}");
        assert!(engine.snapshot().items.is_empty(), "no row may be created");
        engine.power_firing.store(false, Ordering::SeqCst);
        let id = engine
            .add_download(AddDownloadRequest {
                url: "http://127.0.0.1:1/a.bin".to_string(),
                ..Default::default()
            })
            .expect("add after countdown cleared");
        assert!(engine.snapshot().items.iter().any(|i| i.id == id));
        let _ = fs::remove_dir_all(&dir);
    }
    #[tokio::test]
    async fn invalid_proxy_keeps_the_app_reachable_but_blocks_downloads() {
        let dir = fresh_dir("proxy_invalid");
        let mut cfg = test_config(&dir);
        cfg.proxy_url = Some("http://".to_string());

        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("an invalid proxy must not exit before the UI starts");
        assert!(engine.proxy_config_error().is_some());

        let err = engine
            .add_download(AddDownloadRequest {
                url: "https://example.com/a.bin".to_string(),
                ..Default::default()
            })
            .expect_err("downloads must stay blocked while the proxy is invalid");
        assert!(matches!(err, EngineError::ProxyInvalid(_)), "{err:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn remote_zip_errors_are_redacted_before_they_reach_the_ui() {
        let dir = fresh_dir("remote_zip_redact");
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");
        let (_tx, cancel) = tokio::sync::watch::channel(());
        let err = engine
            .inspect_remote_zip(
                "http://user:pw@127.0.0.1:1/a.zip?token=SECRET",
                &HeaderMap::new(),
                &cancel,
            )
            .await
            .expect_err("no server listens on port 1");
        assert!(!err.contains("SECRET"), "{err}");
        assert!(!err.contains("user:pw"), "{err}");
        assert!(!err.contains("pw@"), "{err}");
        // The signed query value is masked, not embedded: proves redaction ran on the
        // reqwest error text (the client itself would print the raw URL).
        assert!(err.contains("token=***"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn scheme_less_proxy_is_normalized_before_the_client_is_built() {
        let dir = fresh_dir("proxy_scheme_less");
        let mut cfg = test_config(&dir);
        cfg.proxy_url = Some(" 127.0.0.1:8080 ".to_string());
        cfg.normalize();
        assert_eq!(cfg.proxy_url.as_deref(), Some("http://127.0.0.1:8080"));

        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("a normalizable proxy must not block startup");
        assert!(engine.proxy_config_error().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn socks_proxy_is_rejected_instead_of_failing_every_transfer() {
        // reqwest is built without the `socks` feature: accepting a SOCKS URL here would build a
        // client that cannot connect at all, so it must be reported as a configuration error.
        let dir = fresh_dir("proxy_socks");
        let mut cfg = test_config(&dir);
        cfg.proxy_url = Some("socks5://127.0.0.1:1080".to_string());

        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("an unsupported proxy scheme must not exit before the UI starts");
        assert!(
            engine
                .proxy_config_error()
                .is_some_and(|message| message.contains("socks5")),
            "{:?}",
            engine.proxy_config_error()
        );

        assert!(
            engine
                .set_proxy(Some("socks5h://proxy.example:1080"))
                .is_err(),
            "set_proxy must refuse an unsupported scheme"
        );
        assert!(engine.proxy_config_error().is_some());

        // A later valid HTTP proxy clears the block.
        engine
            .set_proxy(Some("http://127.0.0.1:8080"))
            .expect("http proxy");
        assert!(engine.proxy_config_error().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fixing_the_proxy_starts_the_parked_queue_immediately() {
        let dir = fresh_dir("proxy_unpark");
        let body = payload(2048);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body.len(), ""))];
            }
            vec![
                Step::Write(head_ok(body.len(), "")),
                // Keep the transfer active long enough to pause it mid-body.
                Step::Sleep(Duration::from_millis(400)),
                Step::Write(body.clone()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
        let mut rx = engine.subscribe();

        let id = add_url(&engine, &url);
        wait_within(&mut rx, id, |s| s.is_active(), 5)
            .await
            .expect("download active");
        engine.pause(id);
        wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
            .await
            .expect("download paused");

        // While the proxy is invalid, a resume requeues the row but must not start it.
        engine
            .set_proxy(Some("http://"))
            .expect_err("an invalid proxy must be rejected");
        engine.resume(id);
        let paused_task_done = engine.snapshot();
        assert!(matches!(
            paused_task_done
                .items
                .iter()
                .find(|i| i.id == id)
                .expect("item")
                .status,
            DownloadStatus::Queued
        ));
        assert_eq!(
            paused_task_done.active_count, 0,
            "nothing may start while the proxy is invalid"
        );

        // Correcting the proxy must start the parked row immediately, not after the 30 s tick.
        engine.set_proxy(None).expect("clear proxy");
        let done = wait_within(&mut rx, id, is_final, 5)
            .await
            .expect("parked download must start as soon as the proxy is fixed");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn remote_zip_headers_carry_same_origin_browser_context() {
        let dir = fresh_dir("rz_headers");
        let engine = engine_for(&dir, |_| {});
        engine
            .add_download(AddDownloadRequest {
                url: "https://example.com/a.zip".to_string(),
                referrer: Some("https://example.com/page?token=1".to_string()),
                user_agent: Some("LeanGet-Test/1".to_string()),
                cookies: Some("sid=1".to_string()),
                ..Default::default()
            })
            .expect("add");
        let item = engine.snapshot().items[0].clone();

        let headers = remote_zip_headers(&item, &item.url);
        assert_eq!(
            headers
                .get(reqwest::header::COOKIE)
                .and_then(|v| v.to_str().ok()),
            Some("sid=1")
        );
        assert_eq!(
            headers
                .get(reqwest::header::REFERER)
                .and_then(|v| v.to_str().ok()),
            Some("https://example.com/page?token=1")
        );
        assert_eq!(
            headers
                .get(reqwest::header::USER_AGENT)
                .and_then(|v| v.to_str().ok()),
            Some("LeanGet-Test/1")
        );

        let cross_origin = remote_zip_headers(&item, "https://cdn.example.net/a.zip");
        assert!(cross_origin.get(reqwest::header::COOKIE).is_none());
        assert_eq!(
            cross_origin
                .get(reqwest::header::REFERER)
                .and_then(|v| v.to_str().ok()),
            Some("https://example.com")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_header_values_are_dropped_at_ingestion() {
        let dir = fresh_dir("bad_headers");
        let engine = engine_for(&dir, |_| {});
        let id = engine
            .add_download(AddDownloadRequest {
                url: "https://example.com/a.zip".to_string(),
                referrer: Some("https://example.com/p\r\nInjected: yes".to_string()),
                user_agent: Some("Bad\r\nInjected: yes".to_string()),
                cookies: Some("sid=1\r\nInjected: yes".to_string()),
                ..Default::default()
            })
            .expect("add must not fail or panic on invalid header values");
        let item = engine
            .snapshot()
            .items
            .iter()
            .find(|item| item.id == id)
            .expect("item")
            .clone();
        assert!(item.user_agent.is_none(), "{:?}", item.user_agent);
        assert!(item.cookies.is_none());
        assert!(item.referrer.is_none(), "{:?}", item.referrer);

        let valid_id = engine
            .add_download(AddDownloadRequest {
                url: "https://example.com/b.zip".to_string(),
                user_agent: Some("LeanGet-Test/1".to_string()),
                cookies: Some("sid=1".to_string()),
                ..Default::default()
            })
            .expect("valid add");
        let valid = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == valid_id)
            .expect("valid item")
            .clone();
        assert_eq!(valid.user_agent.as_deref(), Some("LeanGet-Test/1"));
        assert_eq!(valid.cookies.as_deref(), Some("sid=1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn eta_average_ignores_short_throughput_bursts() {
        // Steady 1 MB/s for a while, then one very bursty 50 ms sample at 10 MB/s.
        let mut avg = 0.0;
        for _ in 0..200 {
            avg = ema_step(avg, 1_000_000.0, 0.1, ETA_SPEED_TAU_SECS);
        }
        let before = avg;
        avg = ema_step(avg, 10_000_000.0, 0.05, ETA_SPEED_TAU_SECS);
        assert!(
            (avg - before) / before < 0.07,
            "burst moved the average too much: {avg}"
        );
    }

    #[test]
    fn eta_average_is_independent_of_sampling_interval() {
        let (mut fine, mut coarse) = (1_000_000.0, 1_000_000.0);
        for _ in 0..100 {
            fine = ema_step(fine, 2_000_000.0, 0.1, ETA_SPEED_TAU_SECS);
        }
        for _ in 0..10 {
            coarse = ema_step(coarse, 2_000_000.0, 1.0, ETA_SPEED_TAU_SECS);
        }
        assert!((fine - coarse).abs() / fine < 1e-6);
    }

    #[test]
    fn eta_average_seeds_from_first_sample_and_converges() {
        assert_eq!(ema_step(0.0, 500.0, 0.1, ETA_SPEED_TAU_SECS), 500.0);
        let mut avg = 100.0;
        for _ in 0..600 {
            avg = ema_step(avg, 1000.0, 0.1, ETA_SPEED_TAU_SECS);
        }
        assert!((avg - 1000.0).abs() < 1.0);
    }

    fn test_control() -> ActiveControl {
        ActiveControl {
            cancel_tx: watch::channel(StopReason::Running).0,
            live_bytes: Arc::new(AtomicU64::new(0)),
            last_sample_bytes: 0,
            last_sample_at: Instant::now(),
            smoothed_speed: 0.0,
            eta_speed: 0.0,
            eta_warm_secs: 0.0,
            eta_shown: None,
            eta_shown_at: None,
            resume_after_stop: false,
            delete_target_on_remove: false,
            segment_counters: Arc::new(Mutex::new(Vec::new())),
        }
    }

    #[test]
    fn eta_counts_down_steadily_and_ignores_estimate_noise() {
        // 600 s remain and the true value falls 1 s per second, but every estimate is off by
        // +-250 s (alternating), as raw throughput noise would make it.
        let mut shown = eta_countdown_step(None, Some(600.0), 0.0);
        assert_eq!(shown, Some(600.0));
        let mut max_step_back = 0.0_f64;
        for tick in 0..60 {
            let truth = 600.0 - f64::from(tick + 1);
            let noisy = if tick % 2 == 0 {
                truth - 250.0
            } else {
                truth + 250.0
            };
            let next = eta_countdown_step(shown, Some(noisy), 1.0);
            let (prev, now) = (shown.unwrap_or(0.0), next.unwrap_or(0.0));
            // Counting down is 1 s per second; noise may add or remove only a few seconds.
            max_step_back = max_step_back.max((now - prev).abs());
            shown = next;
        }
        // Raw estimates swing by 500 s per second; the shown value may move only a few seconds.
        assert!(
            max_step_back < 30.0,
            "ETA jumped by {max_step_back} s in one second"
        );
        // After a minute the display must still sit near the real remaining time (540 s).
        let end = shown.unwrap_or(0.0);
        assert!((end - 540.0).abs() < 30.0, "ETA drifted to {end}");
    }

    #[test]
    fn eta_converges_to_a_sustained_new_estimate() {
        let mut shown = Some(600.0);
        for _ in 0..180 {
            shown = eta_countdown_step(shown, Some(200.0), 1.0);
        }
        // True remaining time fell to 200 s, so the estimate stays at 200; shown must follow.
        assert!(shown.unwrap_or(f64::MAX) < 205.0);
    }

    #[test]
    fn eta_keeps_counting_down_without_an_estimate_and_never_goes_negative() {
        let shown = eta_countdown_step(Some(10.0), None, 4.0);
        assert_eq!(shown, Some(6.0));
        assert_eq!(eta_countdown_step(Some(2.0), None, 5.0), Some(0.0));
    }

    #[test]
    fn eta_is_hidden_during_warmup_then_seeded_and_zero_when_complete() {
        let now = Instant::now();
        let mut ctrl = test_control();
        ctrl.eta_warm_secs = 1.0;
        assert_eq!(stable_eta_secs(&mut ctrl, 1000, 100, 100, now), None);

        ctrl.eta_warm_secs = 3.5;
        assert_eq!(stable_eta_secs(&mut ctrl, 1000, 100, 100, now), Some(9));
        // No speed known yet: nothing to show on a fresh control, and completion still yields 0.
        let mut fresh = test_control();
        fresh.eta_warm_secs = 5.0;
        assert_eq!(stable_eta_secs(&mut fresh, 1000, 100, 0, now), None);
        assert_eq!(stable_eta_secs(&mut fresh, 1000, 1000, 0, now), Some(0));
    }
    use crate::config::*;
    use crate::core::hash::compute_sha256_hex;
    use crate::core::model::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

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
                DownloadStatus::Probing
                    | DownloadStatus::Downloading
                    | DownloadStatus::Finalizing
                    | DownloadStatus::Completed
            )
        })
        .await;
        let snap_after = engine.snapshot();
        assert!(
            snap_after.active_count >= 2
                || matches!(
                    snap_after
                        .items
                        .iter()
                        .find(|i| i.id == id2)
                        .expect("item 2")
                        .status,
                    DownloadStatus::Downloading
                        | DownloadStatus::Finalizing
                        | DownloadStatus::Completed
                )
        );

        engine.cancel_remove(id1, false);
        engine.cancel_remove(id2, false);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // While the resume metadata is rewritten for a new URL, nothing may start the row: the task
    // would read the old metadata and discard the partial data.
    #[tokio::test]
    async fn a_row_being_relinked_cannot_be_started_or_relinked_again() {
        let dir = fresh_dir("relink_guard");
        let engine = engine_for(&dir, |_| {});
        let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        engine.pause(id);
        wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
            .await
            .expect("paused");
        engine.state.lock().expect("state").relinking.insert(id);

        engine.resume(id);
        engine.start_now(id);
        assert!(engine.download_next(id));
        assert!(engine.state.lock().expect("state").active.is_empty());
        assert!(engine.update_url(id, url.clone()).is_err());

        engine.state.lock().expect("state").relinking.clear();
        engine.pause(id);
        engine.update_url(id, url).expect("relink");
        let state = engine.state.lock().expect("state");
        assert!(state.relinking.is_empty());
        assert!(
            state.active.contains_key(&id),
            "a relinked row starts again"
        );
        drop(state);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // If the `.meta` rewrite fails, the row must fall back to the old URL and stay paused:
    // queueing it with a new URL would make the next start delete the valid partial data.
    #[tokio::test]
    async fn a_failed_relink_meta_write_restores_the_previous_url() {
        let dir = fresh_dir("relink_meta_fail");
        let engine = engine_for(&dir, |_| {});
        let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        engine.pause(id);
        wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
            .await
            .expect("paused");

        let (old_url, meta_path) = {
            let guard = engine.state.lock().expect("state");
            let item = guard.items.iter().find(|item| item.id == id).expect("item");
            (item.url.clone(), item.meta_path.clone())
        };
        let meta = PartMeta {
            url: old_url.clone(),
            etag: None,
            last_modified: None,
            total_bytes: Some(1024),
            supports_ranges: true,
            segments: Vec::new(),
        };
        assert!(save_part_meta(&meta_path, &meta), "seed resume metadata");

        engine.fail_meta_save.store(true, Ordering::SeqCst);
        let err = engine.update_url(id, "https://example.com/new.bin".to_string());
        assert!(matches!(err, Err(EngineError::Io(_))), "{err:?}");

        let guard = engine.state.lock().expect("state");
        let item = guard.items.iter().find(|item| item.id == id).expect("item");
        assert_eq!(item.url, old_url, "the row kept the unpersisted new URL");
        assert!(matches!(item.status, DownloadStatus::Paused));
        assert!(guard.relinking.is_empty(), "the row must not stay locked");
        drop(guard);
        assert_eq!(
            load_part_meta(&meta_path).expect("meta").url,
            old_url,
            "the meta file must still match the restored row URL"
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // Naming probes the disk outside the state lock; parallel adds must still never share a target.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn parallel_adds_of_one_name_get_distinct_targets() {
        let dir = fresh_dir("parallel_names");
        let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
        let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let engine = Arc::clone(&engine);
                let url = url.clone();
                std::thread::spawn(move || {
                    for _ in 0..8 {
                        engine
                            .add_download(AddDownloadRequest {
                                url: url.clone(),
                                filename: Some("same.bin".to_string()),
                                ..Default::default()
                            })
                            .expect("add");
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("worker");
        }

        let snap = engine.snapshot();
        let targets: std::collections::HashSet<String> = snap
            .items
            .iter()
            .map(|i| i.target_path.to_string_lossy().to_lowercase())
            .collect();
        let ids: std::collections::HashSet<DownloadId> = snap.items.iter().map(|i| i.id).collect();
        assert_eq!((snap.items.len(), targets.len(), ids.len()), (64, 64, 64));

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn queue_storm_respects_caps_and_never_resurrects_completed() {
        use std::collections::{HashMap, HashSet};

        fn is_final_status(status: &DownloadStatus) -> bool {
            matches!(
                status,
                DownloadStatus::Completed | DownloadStatus::Failed { .. }
            )
        }

        let dir = fresh_dir("queue_storm");
        let body = payload(4096);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                // No Accept-Ranges: every toy download stays on the single-stream path.
                return vec![Step::Write(head_ok(body.len(), ""))];
            }
            vec![
                Step::Write(head_ok(body.len(), "")),
                Step::Sleep(Duration::from_millis(30)),
                Step::Write(body.clone()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |cfg| {
            cfg.max_concurrent_downloads = 6;
            cfg.segments_per_download = 8;
        });
        let ids: Vec<DownloadId> = (0..200)
            .map(|i| {
                engine
                    .add_download(AddDownloadRequest {
                        url: url.clone(),
                        filename: Some(format!("storm-{i:03}.bin")),
                        ..Default::default()
                    })
                    .expect("add")
            })
            .collect();
        assert_eq!(engine.snapshot().items.len(), 200);

        let mut canceled: HashSet<DownloadId> = HashSet::new();
        let mut terminal_seen: HashMap<DownloadId, DownloadStatus> = HashMap::new();

        let check = |snap: &EngineSnapshot,
                     canceled: &HashSet<DownloadId>,
                     terminal_seen: &mut HashMap<DownloadId, DownloadStatus>| {
            let active = snap.items.iter().filter(|i| i.status.is_active()).count();
            assert!(
                active <= 6,
                "more than 6 downloads active at once: {active}"
            );
            assert_eq!(
                snap.active_count, active,
                "active_count disagrees with the per-item statuses"
            );
            assert_eq!(
                snap.items.len(),
                200 - canceled.len(),
                "a removed row came back"
            );
            for item in snap.items.iter() {
                if terminal_seen
                    .get(&item.id)
                    .is_some_and(|previous| matches!(previous, DownloadStatus::Completed))
                {
                    assert!(
                        matches!(item.status, DownloadStatus::Completed),
                        "completed download {:?} reverted to {:?}",
                        item.id,
                        item.status
                    );
                }
                if is_final_status(&item.status) {
                    terminal_seen.insert(item.id, item.status.clone());
                }
                if matches!(item.status, DownloadStatus::Completed) {
                    assert_eq!(
                        item.total_bytes,
                        Some(item.downloaded_bytes),
                        "completed item {:?} reports {} of {:?} bytes",
                        item.id,
                        item.downloaded_bytes,
                        item.total_bytes
                    );
                }
            }
        };

        // Deterministic xorshift so the storm is reproducible.
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_cancel = 0usize;
        let storm_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < storm_deadline {
            let snap = engine.snapshot();
            check(&snap, &canceled, &mut terminal_seen);
            for _ in 0..4 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let id = ids[(rng as usize) % ids.len()];
                if canceled.contains(&id) {
                    continue;
                }
                match rng % 5 {
                    0 => engine.pause(id),
                    1 => engine.resume(id),
                    2 => {
                        engine.download_next(id);
                    }
                    _ => {}
                }
            }
            if canceled.len() < 20 && next_cancel < ids.len() {
                let id = ids[next_cancel];
                if !canceled.contains(&id) {
                    engine.cancel_remove(id, false);
                    canceled.insert(id);
                }
            }
            next_cancel += 1;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Stop perturbing, requeue anything paused, and require a complete drain.
        engine.resume_all();
        let drain_deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let snap = engine.snapshot();
            check(&snap, &canceled, &mut terminal_seen);
            let outstanding = snap
                .items
                .iter()
                .filter(|item| !is_final_status(&item.status))
                .count();
            // `execute_download` persists the completed row before `run_download_task` removes
            // the task from `active` and increments the lifetime counter in the same critical
            // section. A drained snapshot can therefore still be one increment behind, so wait
            // for the task table as well before asserting on the completion stats.
            let tasks_running = engine
                .state
                .lock()
                .map(|guard| !guard.active.is_empty())
                .unwrap_or(true);
            if outstanding == 0 && snap.active_count == 0 && !tasks_running {
                break;
            }
            assert!(
                Instant::now() < drain_deadline,
                "the queue did not drain: {outstanding} items still running"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let final_snap = engine.snapshot();
        assert_eq!(final_snap.items.len(), 200 - canceled.len());
        assert!(
            final_snap
                .items
                .iter()
                .all(|item| matches!(item.status, DownloadStatus::Completed))
        );
        assert_eq!(final_snap.active_count, 0);
        let completed_rows = final_snap
            .items
            .iter()
            .filter(|item| matches!(item.status, DownloadStatus::Completed))
            .count();
        assert!(
            final_snap.stats.total_completed_count as usize >= completed_rows,
            "completion stats lost finished downloads: {} < {completed_rows}",
            final_snap.stats.total_completed_count
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // `wait_for_active_tasks` returning means the quit path observed no running work. A caller
    // reading `snapshot()` right afterwards must not see the `Finalizing` value the task
    // published before it wrote the final status.
    #[tokio::test]
    async fn wait_for_active_tasks_publishes_the_quiescent_state() {
        let dir = fresh_dir("wait_publishes");
        let target = dir.join("done.bin");
        let item = DownloadItem {
            id: DownloadId(1),
            url: "https://example.com/done.bin".to_string(),
            filename: "done.bin".to_string(),
            part_path: part_path_for(&target),
            meta_path: meta_path_for(&target),
            target_path: target,
            status: DownloadStatus::Finalizing,
            total_bytes: Some(1),
            downloaded_bytes: 1,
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
        };
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            PersistedState {
                items: vec![item],
                ..Default::default()
            },
            dir.join("state.toml"),
        )
        .expect("engine");
        engine.publish_snapshot();
        assert!(matches!(
            engine.snapshot().items[0].status,
            DownloadStatus::Finalizing
        ));

        if let Ok(mut guard) = engine.state.lock()
            && let Some(item) = Arc::make_mut(&mut guard.items).front_mut()
        {
            Arc::make_mut(item).status = DownloadStatus::Completed;
        }
        engine.wait_for_active_tasks(Duration::from_millis(200));
        assert!(
            matches!(engine.snapshot().items[0].status, DownloadStatus::Completed),
            "a stale Finalizing snapshot survived the wait"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn state_save_lock_prevents_older_snapshot_from_winning() {
        let dir = fresh_dir("state_save_lock");
        let engine = engine_for(&dir, |_| {});
        let path = dir.join("state.toml");
        let guard = engine
            .state_persister
            .test_save_lock()
            .lock()
            .expect("hold save lock");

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

    // LG-025: the quit path waits (bounded) for the state writer before the IPC pipe is
    // released, so a detached worker cannot rename an older snapshot over a newer
    // instance's state. While the save lock is wedged the wait must time out; after the
    // release it must join the worker.
    #[tokio::test]
    async fn quit_wait_for_state_writer_is_bounded_and_then_joins() {
        let dir = fresh_dir("state_writer_quit_wait");
        let engine = engine_for(&dir, |_| {});
        let guard = engine
            .state_persister
            .test_save_lock()
            .lock()
            .expect("hold save lock");
        engine.request_persist_state();

        assert!(
            !engine.wait_for_state_writer(Duration::from_millis(150)),
            "wedged writer must time out instead of hanging quit"
        );
        drop(guard);
        assert!(
            engine.wait_for_state_writer(Duration::from_secs(5)),
            "released writer must join"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    // LG-019: URL userinfo credentials live in a memory-only Authorization header; the
    // persisted URL/referrer and the state file never carry them (or their base64 form).
    #[tokio::test]
    async fn url_userinfo_credentials_are_memory_only() {
        let dir = fresh_dir("userinfo_memory_only");
        let engine = engine_for(&dir, |_| {});
        let id = engine
            .add_download(AddDownloadRequest {
                url: "https://user:pass@127.0.0.1:1/secret.zip".to_string(),
                referrer: Some("https://user:pass@example.com/page".to_string()),
                ..Default::default()
            })
            .expect("add");

        let item = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .expect("row")
            .clone();
        assert_eq!(item.url, "https://127.0.0.1:1/secret.zip");
        assert!(item.had_url_auth);
        assert_eq!(item.url_auth_header.as_deref(), Some("Basic dXNlcjpwYXNz"));
        assert_eq!(item.referrer.as_deref(), Some("https://example.com/page"));

        engine.flush_state().expect("flush");
        let saved = fs::read_to_string(dir.join("state.toml")).expect("state file");
        assert!(!saved.contains("user:pass"), "{saved}");
        assert!(!saved.contains("dXNlcjpwYXNz"), "{saved}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn startup_with_200_persisted_items_restores_paused_and_does_not_block() {
        let dir = fresh_dir("startup_200");
        let state_file = dir.join("state.toml");
        let mut items = Vec::new();
        for i in 0..200u64 {
            let name = format!("item-{i:03}.bin");
            let target = dir.join(&name);
            let status = match i % 4 {
                0 => DownloadStatus::Completed,
                1 => DownloadStatus::Downloading,
                2 => DownloadStatus::Probing,
                _ => DownloadStatus::Queued,
            };
            items.push(DownloadItem {
                id: DownloadId(i + 1),
                url: format!("https://example.com/{name}"),
                filename: name.clone(),
                part_path: part_path_for(&target),
                meta_path: meta_path_for(&target),
                target_path: target,
                status,
                total_bytes: Some(4096),
                downloaded_bytes: 1024,
                speed_bps: 1234,
                eta_secs: Some(7),
                supports_ranges: i % 2 == 0,
                etag: Some("\"v1\"".to_string()),
                last_modified: None,
                referrer: None,
                user_agent: Some("LeanGet-Test/1".to_string()),
                cookies: None,
                had_cookies: false,
                url_auth_header: None,
                had_url_auth: false,
                post_phase: None,
                post_started_unix: None,
                created_at_unix: i,
                segment_progress: vec![0.25, 0.5],
                // None of the target files exist; startup must not probe or block on them.
                expected_sha256: None,
                sha256_verified: None,
                sha256_error: None,
                extract_error: None,
                post_extract_done: false,
            });
        }
        PersistedState {
            items,
            stats: PersistedStats {
                total_bytes_downloaded: 200 * 1024,
                total_completed_count: 50,
                peak_speed_bps: 1_000_000,
            },
            ..Default::default()
        }
        .save_to(&state_file)
        .expect("write 200-item state");

        let loaded = PersistedState::load_from(&state_file);
        assert_eq!(loaded.items.len(), 200);
        assert!(
            loaded.items.iter().all(|item| !matches!(
                item.status,
                DownloadStatus::Queued | DownloadStatus::Downloading | DownloadStatus::Probing
            )),
            "no download may be left in a transient state after a restart"
        );
        for item in &loaded.items {
            assert_eq!(item.speed_bps, 0, "stale speed must be cleared on load");
            assert_eq!(item.eta_secs, None, "stale ETA must be cleared on load");
        }
        assert!(
            loaded
                .items
                .iter()
                .filter(|item| matches!(item.status, DownloadStatus::Paused))
                .count()
                >= 100,
            "in-flight statuses must be restored as Paused"
        );

        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            loaded,
            state_file,
        )
        .expect("a 200-item state must not block startup");
        let snap = engine.snapshot();
        assert_eq!(snap.items.len(), 200);
        assert_eq!(
            snap.active_count, 0,
            "nothing may start before the user asks"
        );
        assert_eq!(snap.stats.total_completed_count, 50);
        // A missing final file is left untouched at startup; the duplicate guard ignores it.
        assert!(
            engine
                .find_existing_completed("https://example.com/item-000.bin")
                .is_none()
        );
        let next = engine
            .add_download(AddDownloadRequest {
                url: "https://127.0.0.1:1/next.bin".to_string(),
                ..Default::default()
            })
            .expect("add after restore");
        assert_eq!(
            next.0, 201,
            "ids must continue after the largest persisted id"
        );
        assert_eq!(engine.snapshot().items.len(), 201);
        engine.cancel_remove(next, false);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn requested_state_persist_is_flushed_on_shutdown() {
        let dir = fresh_dir("state_flush");
        let engine = engine_for(&dir, |_| {});
        add_url(&engine, "https://example.com/flush-me.bin");
        engine.flush_state().expect("flush state");
        let loaded = PersistedState::load_from(&dir.join("state.toml"));
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].url, "https://example.com/flush-me.bin");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn site_rule_subfolder_keeps_components_and_rejects_escapes() {
        assert_eq!(
            site_rule_subfolder_path("Work/Invoices").as_deref(),
            Some(std::path::Path::new("Work/Invoices"))
        );
        assert_eq!(
            site_rule_subfolder_path("Work\\Invoices").as_deref(),
            Some(std::path::Path::new("Work/Invoices"))
        );
        assert!(site_rule_subfolder_path("..").is_none());
        assert!(site_rule_subfolder_path("A/../../B").is_none());
        assert!(site_rule_subfolder_path("C:\\Windows").is_none());
        assert_eq!(site_rule_subfolder_path(""), None);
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
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert_eq!(done.sha256_verified, Some(true));
        assert!(done.target_path.to_string_lossy().contains("LocalHost"));
        assert!(engine.find_existing_completed(&url).is_some());
        assert!(engine.snapshot().stats.total_completed_count >= 1);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn duplicate_guard_uses_the_canonical_url_without_fragments() {
        // AIO P3-7: ingestion stores the canonical URL and the duplicate lookup compares the
        // same form, so a `#fragment` no longer hides an existing completed download.
        let dir = fresh_dir("canonical_duplicate");
        let (url, _log, server) = spawn_script_server(ranged_handler(payload(2048), "")).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();

        let id = add_url(&engine, &format!("{url}#section-2"));
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert_eq!(
            done.url, url,
            "the stored URL must drop the fragment that is never sent on the wire"
        );
        assert!(
            engine.find_existing_completed(&url).is_some(),
            "a fragment-less lookup must find the completed row"
        );
        assert!(
            engine
                .find_existing_completed(&format!("{url}#another"))
                .is_some(),
            "a new fragment must not make the same resource look new"
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn snapshot_rows_are_copy_on_write_and_insert_bumps_the_membership_revision() {
        let dir = fresh_dir("snapshot_cow");
        let (url, _log, server) = spawn_script_server(ranged_handler(payload(2048), "")).await;
        let engine = engine_for(&dir, |_| {});

        let id_one = engine
            .add_download(AddDownloadRequest {
                url: url.clone(),
                filename: Some("one.bin".to_string()),
                ..Default::default()
            })
            .expect("add first");
        let snap_one = engine.snapshot();
        assert_eq!(snap_one.items.len(), 1);
        let revision_one = snap_one.ids_revision;

        let id_two = engine
            .add_download(AddDownloadRequest {
                url: url.clone(),
                filename: Some("two.bin".to_string()),
                ..Default::default()
            })
            .expect("add second");
        let snap_two = engine.snapshot();

        assert_eq!(snap_two.items.len(), 2);
        assert_eq!(snap_two.ids_revision, revision_one.wrapping_add(1));
        assert!(snap_two.items.iter().any(|i| i.id == id_two));
        // The previously published snapshot is a point-in-time view: `Arc::make_mut` must have
        // cloned the rows instead of mutating the list the old snapshot still shares.
        assert_eq!(
            snap_one.items.len(),
            1,
            "a published snapshot was mutated through COW"
        );
        assert_eq!(snap_one.items[0].id, id_one);
        assert_eq!(snap_one.ids_revision, revision_one);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn status_transitions_do_not_bump_the_membership_revision() {
        let dir = fresh_dir("revision_status");
        let body = payload(2048);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body.len(), ""))];
            }
            vec![
                Step::Write(head_ok(body.len(), "")),
                Step::Sleep(Duration::from_millis(400)),
                Step::Write(body.clone()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        wait_within(&mut rx, id, |s| s.is_active(), 5)
            .await
            .expect("download active");
        let revision = engine.snapshot().ids_revision;

        engine.pause(id);
        wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
            .await
            .expect("download paused");

        assert_eq!(
            engine.snapshot().ids_revision,
            revision,
            "a status-only change must not look like a membership change"
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn clear_completed_removes_only_completed_rows_and_bumps_the_revision_once() {
        let dir = fresh_dir("clear_completed_revision");
        let body = payload(2048);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body.len(), ""))];
            }
            vec![
                Step::Write(head_ok(body.len(), "")),
                Step::Sleep(Duration::from_millis(500)),
                Step::Write(body.clone()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
        let mut rx = engine.subscribe();

        // The first download sleeps in its body; the second stays queued behind the limit and is
        // paused, so it is not terminal and must survive `clear_completed`.
        let done_id = add_url(&engine, &url);
        wait_within(&mut rx, done_id, |s| s.is_active(), 5)
            .await
            .expect("first active");
        let held_id = add_url(&engine, &url);
        engine.pause(held_id);
        let done = wait_within(&mut rx, done_id, is_final, 5)
            .await
            .expect("first final");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );

        let before = engine.snapshot();
        assert!(before.has_completed);
        assert_eq!(before.items.len(), 2);
        let revision = before.ids_revision;

        engine.clear_completed();
        let after = engine.snapshot();
        assert_eq!(
            after.items.len(),
            1,
            "only the completed row may be removed"
        );
        assert_eq!(after.items[0].id, held_id);
        assert!(!after.has_completed);
        assert_eq!(after.ids_revision, revision.wrapping_add(1));

        // Nothing left to clear: a second call is a no-op, not another revision bump.
        engine.clear_completed();
        assert_eq!(engine.snapshot().ids_revision, revision.wrapping_add(1));

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn snapshot_reports_max_active_eta_and_ignores_inactive_rows() {
        let dir = fresh_dir("snapshot_active_eta");
        let engine = engine_for(&dir, |_| {});
        // Spawned transfer tasks do not run before this synchronous test body finishes (it
        // has no awaits), so the statuses/ETAs set under the lock are what build_snapshot sees.
        let first = add_url(&engine, "https://example.com/first.bin");
        let second = add_url(&engine, "https://example.com/second.bin");
        let paused = add_url(&engine, "https://example.com/paused.bin");
        let completed = add_url(&engine, "https://example.com/completed.bin");
        {
            let mut guard = engine.state.lock().expect("state lock");
            {
                let row = guard.item_mut(first).expect("first row");
                row.status = DownloadStatus::Downloading;
                row.eta_secs = Some(30);
            }
            {
                let row = guard.item_mut(second).expect("second row");
                row.status = DownloadStatus::Downloading;
                row.eta_secs = Some(90);
            }
            {
                let row = guard.item_mut(paused).expect("paused row");
                row.status = DownloadStatus::Paused;
                row.eta_secs = Some(900);
            }
            {
                let row = guard.item_mut(completed).expect("completed row");
                row.status = DownloadStatus::Completed;
                row.eta_secs = Some(500);
            }
            assert_eq!(build_snapshot(&guard, 0).active_eta_max, Some(90));

            // An active row without an ETA stops contributing; inactive ETAs are ignored.
            guard.item_mut(second).expect("second row").eta_secs = None;
            assert_eq!(build_snapshot(&guard, 0).active_eta_max, Some(30));

            guard.item_mut(first).expect("first row").eta_secs = None;
            assert_eq!(build_snapshot(&guard, 0).active_eta_max, None);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sample_active_progress_updates_every_active_row_in_one_pass() {
        let dir = fresh_dir("sample_single_pass");
        let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
        // Rows only: with one concurrency slot and no awaited task, only `first` is auto-started
        // and the spawned transfer tasks never get polled before the synchronous sample below.
        let first = add_url(&engine, "https://example.com/first.bin");
        let second = add_url(&engine, "https://example.com/second.bin");
        let idle = add_url(&engine, "https://example.com/idle.bin");
        let finalizing = add_url(&engine, "https://example.com/finalizing.bin");

        {
            let mut guard = engine.state.lock().expect("state lock");
            for id in [first, second] {
                let mut ctrl = test_control();
                ctrl.live_bytes = Arc::new(AtomicU64::new(4_096));
                ctrl.last_sample_bytes = 0;
                ctrl.last_sample_at = Instant::now() - Duration::from_secs(1);
                // Segment fractions are computed into the row buffer in the
                // apply pass: first -> 0.5 and (zero length) 1.0, second -> 0.25.
                ctrl.segment_counters = Arc::new(Mutex::new(if id == first {
                    vec![
                        (Arc::new(AtomicU64::new(50)), Arc::new(AtomicU64::new(100))),
                        (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))),
                    ]
                } else {
                    vec![(Arc::new(AtomicU64::new(25)), Arc::new(AtomicU64::new(100)))]
                }));
                guard.active.insert(id, ctrl);
            }
            // An active Finalizing row with sentinel values: the sample must
            // leave downloaded/speed/segment_progress untouched (0.123 differs
            // from the 0.99 its counters would produce) and out of the total.
            let mut fin_ctrl = test_control();
            fin_ctrl.live_bytes = Arc::new(AtomicU64::new(4_096));
            fin_ctrl.last_sample_bytes = 0;
            fin_ctrl.last_sample_at = Instant::now() - Duration::from_secs(1);
            fin_ctrl.segment_counters = Arc::new(Mutex::new(vec![(
                Arc::new(AtomicU64::new(99)),
                Arc::new(AtomicU64::new(100)),
            )]));
            guard.active.insert(finalizing, fin_ctrl);
            let fin_row = guard
                .item_mut(finalizing)
                .expect("finalizing row must exist");
            fin_row.status = DownloadStatus::Finalizing;
            fin_row.downloaded_bytes = 555;
            fin_row.speed_bps = 12_345;
            fin_row.segment_progress = vec![0.123];
        }

        assert!(engine.sample_active_progress());

        let guard = engine.state.lock().expect("state lock");
        for id in [first, second] {
            let item = guard.items.iter().find(|i| i.id == id).expect("active row");
            assert_eq!(
                item.downloaded_bytes, 4_096,
                "active row {id:?} was skipped by the single pass"
            );
            assert!(item.speed_bps > 0, "active row {id:?} kept a zero speed");
        }
        let idle_row = guard.items.iter().find(|i| i.id == idle).expect("idle row");
        assert_eq!(
            idle_row.downloaded_bytes, 0,
            "a row without an active control must stay untouched"
        );
        // Segment fractions landed in the rows' own buffers with the old values.
        let first_row = guard
            .items
            .iter()
            .find(|i| i.id == first)
            .expect("active row");
        assert_eq!(first_row.segment_progress, vec![0.5, 1.0]);
        let second_row = guard
            .items
            .iter()
            .find(|i| i.id == second)
            .expect("active row");
        assert_eq!(second_row.segment_progress, vec![0.25]);
        // The Finalizing row kept every sentinel value...
        let fin_row = guard
            .items
            .iter()
            .find(|i| i.id == finalizing)
            .expect("finalizing row");
        assert_eq!(fin_row.downloaded_bytes, 555);
        assert_eq!(fin_row.speed_bps, 12_345);
        assert_eq!(fin_row.segment_progress, vec![0.123]);
        // ...and its would-be speed is not in the tick total (peak was 0 before).
        let applied_speed: u64 = guard
            .items
            .iter()
            .filter(|i| i.id == first || i.id == second)
            .map(|i| i.speed_bps)
            .sum();
        assert_eq!(guard.stats.peak_speed_bps, applied_speed);
        drop(guard);

        // Second tick through the reused scratch map: `first` advances again,
        // while the retired `second` (sentinel value set by hand) is not touched.
        {
            let mut guard = engine.state.lock().expect("state lock");
            guard.active.remove(&second);
            guard
                .item_mut(second)
                .expect("retired row")
                .downloaded_bytes = 777;
            let ctrl = guard.active.get_mut(&first).expect("first control");
            ctrl.live_bytes.store(8_192, Ordering::Relaxed);
            ctrl.last_sample_bytes = 0;
            ctrl.last_sample_at = Instant::now() - Duration::from_secs(1);
        }
        assert!(engine.sample_active_progress());
        let guard = engine.state.lock().expect("state lock");
        let first_row = guard
            .items
            .iter()
            .find(|i| i.id == first)
            .expect("first row");
        assert_eq!(first_row.downloaded_bytes, 8_192);
        // The reused buffer is rewritten (clear+extend), not appended to.
        assert_eq!(first_row.segment_progress, vec![0.5, 1.0]);
        let second_row = guard
            .items
            .iter()
            .find(|i| i.id == second)
            .expect("retired row");
        assert_eq!(
            second_row.downloaded_bytes, 777,
            "a retired row must not receive a stale scratch update"
        );
    }

    // P3-4: removing a row that still had a crash-left claim marker must not leave it behind.
    #[tokio::test]
    async fn cancel_remove_deletes_a_leftover_claim_marker() {
        let dir = fresh_dir("cancel_claim_marker");
        let target = dir.join("claimed.bin");
        let marker = DownloadEngine::claim_marker_for(&target);
        fs::write(&target, b"").expect("placeholder");
        fs::write(&marker, b"").expect("marker");
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            PersistedState {
                items: vec![DownloadItem {
                    id: DownloadId(1),
                    url: "https://example.com/claimed.bin".to_string(),
                    filename: "claimed.bin".to_string(),
                    target_path: target.clone(),
                    part_path: dir.join("claimed.bin.leanget.part"),
                    meta_path: dir.join("claimed.bin.leanget.meta"),
                    status: DownloadStatus::Completed,
                    total_bytes: Some(0),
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
                }],
                ..Default::default()
            },
            dir.join("state.toml"),
        )
        .expect("engine");

        engine.cancel_remove(DownloadId(1), false);
        for _ in 0..100 {
            if !marker.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !marker.exists(),
            "the claim marker must be swept with the row"
        );
        assert!(
            target.exists(),
            "delete_completed_file=false must keep the target"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn capped_row(dir: &Path, id: u64, status: DownloadStatus) -> DownloadItem {
        DownloadItem {
            id: DownloadId(id),
            url: format!("https://example.com/capped-{id}.bin"),
            filename: format!("capped-{id}.bin"),
            target_path: dir.join(format!("capped-{id}.bin")),
            part_path: dir.join(format!("capped-{id}.bin.leanget.part")),
            meta_path: dir.join(format!("capped-{id}.bin.leanget.meta")),
            status,
            total_bytes: Some(1),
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
        }
    }

    // LG-001: intake must enforce the state-row cap, not only the loader. Oldest
    // terminal rows are pruned to make room and the capped queue round-trips.
    #[tokio::test]
    async fn intake_prunes_oldest_terminal_rows_at_the_state_cap() {
        let dir = fresh_dir("intake_cap_prune");
        let persisted = PersistedState {
            items: vec![
                capped_row(&dir, 1, DownloadStatus::Completed),
                capped_row(&dir, 2, DownloadStatus::Completed),
            ],
            ..Default::default()
        };
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            persisted,
            dir.join("state.toml"),
        )
        .expect("engine");
        engine.state.lock().expect("state lock").item_cap = 2;

        let id = engine
            .add_download(AddDownloadRequest {
                url: "http://127.0.0.1:1/new.bin".to_string(),
                ..Default::default()
            })
            .expect("add at cap prunes an oldest terminal row");
        let snap = engine.snapshot();
        assert_eq!(snap.items.len(), 2, "cap must hold: {:?}", snap.items.len());
        assert_eq!(snap.items[0].id, id);
        assert!(snap.items.iter().any(|i| i.id == DownloadId(1)));
        assert!(
            !snap.items.iter().any(|i| i.id == DownloadId(2)),
            "the oldest terminal row must be the one pruned"
        );

        engine.flush_state().expect("flush capped state");
        let loaded = PersistedState::load_from(&dir.join("state.toml"));
        assert_eq!(loaded.items.len(), 2);
        assert!(!dir.join("state.toml.corrupt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn intake_refuses_when_the_cap_is_full_of_live_rows() {
        let dir = fresh_dir("intake_cap_live");
        let persisted = PersistedState {
            items: vec![
                capped_row(&dir, 1, DownloadStatus::Paused),
                capped_row(&dir, 2, DownloadStatus::Paused),
            ],
            ..Default::default()
        };
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            persisted,
            dir.join("state.toml"),
        )
        .expect("engine");
        engine.state.lock().expect("state lock").item_cap = 2;

        let err = engine
            .add_download(AddDownloadRequest {
                url: "http://127.0.0.1:1/new.bin".to_string(),
                ..Default::default()
            })
            .expect_err("cap full of live rows must refuse intake");
        assert!(matches!(err, EngineError::QueueFull(2)), "{err:?}");
        let ids: Vec<u64> = engine.snapshot().items.iter().map(|i| i.id.0).collect();
        assert_eq!(ids, vec![1, 2], "a refused add must not mutate the queue");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn batch_intake_reports_queue_full_per_url_at_the_cap() {
        let dir = fresh_dir("intake_cap_batch");
        let persisted = PersistedState {
            items: vec![
                capped_row(&dir, 1, DownloadStatus::Completed),
                capped_row(&dir, 2, DownloadStatus::Completed),
            ],
            ..Default::default()
        };
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            persisted,
            dir.join("state.toml"),
        )
        .expect("engine");
        engine.state.lock().expect("state lock").item_cap = 2;

        let requests = (0..3)
            .map(|i| AddDownloadRequest {
                url: format!("http://127.0.0.1:1/batch-{i}.bin"),
                filename: Some(format!("batch-{i}.bin")),
                ..Default::default()
            })
            .collect();
        let results = engine.add_downloads_batch_detailed(requests);
        assert_eq!(results.len(), 3);
        assert!(results[0].1.is_ok(), "{:?}", results[0].1);
        assert!(results[1].1.is_ok(), "{:?}", results[1].1);
        assert!(
            matches!(&results[2].1, Err(EngineError::QueueFull(2))),
            "third URL must report the full queue: {:?}",
            results[2].1
        );
        let snap = engine.snapshot();
        assert_eq!(snap.items.len(), 2);
        let names: Vec<&str> = snap.items.iter().map(|i| i.filename.as_str()).collect();
        assert_eq!(names, vec!["batch-1.bin", "batch-0.bin"]);
        let _ = fs::remove_dir_all(&dir);
    }
}

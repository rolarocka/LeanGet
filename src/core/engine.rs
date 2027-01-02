use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue, REFERER, USER_AGENT};
use reqwest::{Client, StatusCode};
use tokio::sync::watch;
use url::Url;

use crate::config::{Config, MAX_STATE_ITEMS, PersistedState, ScheduleConfig, SiteRule};
use crate::core::archive::ZoneMark;
use crate::core::http::{
    build_redirectless_http_client, canonical_url, referer_for_request, same_origin,
    sanitize_stored_url, strip_url_userinfo_str,
};
use crate::core::log_redact::redact_log_text;
use crate::core::model::{
    DownloadId, DownloadItem, DownloadStatus, EngineSnapshot, PendingPostProcessing, PersistedStats,
};
use crate::core::remote_zip::{
    self, ExtractDestination, RemoteZipEntry, RemoteZipIndex, ZipExtractError, ZipExtractionOutcome,
};
use crate::core::state_persist::StatePersister;
use crate::core::throttle::GlobalThrottle;
use crate::core::update::{UpdateInfo, check_latest_release};
use crate::io::atomic_fs;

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
    #[error("invalid expected SHA-256 hash (expected 64 hex characters)")]
    InvalidExpectedSha256,
    #[error(
        "invalid session cookies (not a valid Cookie header value); refusing to download without them"
    )]
    InvalidCookies,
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
    Http(String),
    #[error("unexpected HTTP status {0}")]
    HttpStatus(StatusCode),
    #[error("filesystem error: {0}")]
    Fs(#[from] atomic_fs::FsError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to build HTTP client: {0}")]
    ClientInit(String),
    #[error("downloads are blocked until the proxy configuration is fixed: {0}")]
    ProxyInvalid(String),
}

impl From<reqwest::Error> for EngineError {
    fn from(err: reqwest::Error) -> Self {
        // LG-006: reqwest errors can embed a credentialed proxy URL; only
        // the redacted text is kept, never the raw error.
        Self::Http(redact_log_text(&err.to_string()))
    }
}

impl EngineError {
    /// The underlying reason without the user-facing "downloads are blocked" prefix. Stored in
    /// `proxy_error` so the per-download error does not repeat the prefix.
    pub(crate) fn proxy_reason(&self) -> String {
        // LG-006: proxy/client errors can embed the credentialed proxy URL;
        // the stored/rendered reason must never carry it (or any signed URL).
        match self {
            Self::ProxyInvalid(reason) => redact_log_text(reason),
            other => redact_log_text(&other.to_string()),
        }
    }
}

pub fn build_engine_runtime() -> Result<tokio::runtime::Runtime, std::io::Error> {
    // P-05: the clamped (2-4) Tokio workers starve up to 48 rustls streams plus the ticker; scale with the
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

mod lifecycle;
mod post_process;
mod queue;
mod relink;
mod snapshot;
#[cfg(test)]
mod tests;

use queue::site_rule_subfolder_path;
pub(in crate::core) use queue::{matching_site_rule, normalized_host, segment_cap_after_probe};
use snapshot::build_snapshot;

pub(in crate::core) const HOST_BACKOFF_SECS: u64 = 120;
/// Starts that may pick up the same interrupted post-processing again. Bounded so a file that
/// takes the process down cannot do so on every start.
pub(in crate::core) const MAX_POST_PROCESSING_RESUMES: u8 = 2;
pub(in crate::core) const HOST_CAP_LIMIT: usize = 64;

/// Records a temporary per-host segment cap after `429`/`503`. Expired entries
/// are pruned first; when the table is still full for a new host, only the
/// earliest-expiry entry is evicted so other throttled hosts keep their backoff.
pub(in crate::core) fn record_host_cap(
    host_caps: &Mutex<HashMap<String, (u8, Instant)>>,
    url: &str,
    cap_segments: u8,
) {
    let Ok(parsed) = Url::parse(url) else {
        return;
    };
    let Some(host) = normalized_host(&parsed) else {
        return;
    };
    if let Ok(mut caps) = host_caps.lock() {
        let now = Instant::now();
        caps.retain(|_, (_, exp)| *exp > now);
        if caps.len() >= HOST_CAP_LIMIT
            && !caps.contains_key(&host)
            && let Some(earliest_key) = caps
                .iter()
                .min_by_key(|(_, (_, exp))| *exp)
                .map(|(k, _)| k.clone())
        {
            caps.remove(&earliest_key);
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

pub(in crate::core) struct EngineState {
    /// Copy-on-write download rows, each row individually `Arc`-shared (LG-005).
    /// `Arc::make_mut` on the deque clones only the pointer spine when a published
    /// snapshot still holds the previous list, and `Arc::make_mut` per row clones
    /// solely the actively-updated rows, so a 20 Hz sample never deep-clones history.
    pub(in crate::core) items: Arc<VecDeque<Arc<DownloadItem>>>,
    /// Bumped when rows are inserted or removed and on every relink URL rewrite (the
    /// initial write and both rollbacks in `replace_url_and_cookies`; not on progress
    /// updates).
    pub(in crate::core) ids_revision: u64,
    /// Bumped on every row status/filename/membership change (see
    /// `EngineSnapshot::content_revision`): the single funnel every audited
    /// status/filename mutation site must call, so no UI cache keyed on it can go stale.
    pub(in crate::core) content_revision: u64,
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
    /// Unknown state-file keys preserved verbatim across saves.
    pub(in crate::core) persisted_extra: toml::Table,
    /// State file was unreadable at load: persisting defaults over it is
    /// refused for the whole session.
    pub(in crate::core) state_load_blocked: bool,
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
        self.bump_content_revision();
        Ok(victims.len())
    }

    /// Single funnel for content changes: every site that mutates a row's
    /// `status` or `filename` (or inserts/removes a row) must call this under
    /// the same state lock, so `content_revision` never lags a visible change.
    pub(in crate::core) fn bump_content_revision(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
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
    /// Optional per-connection slow-drip time budget (D-01), stored in milliseconds
    /// (`0` disables the cap). Updated lock-free from Settings via
    /// `set_connection_time_budget`.
    pub(in crate::core) connection_time_budget: AtomicU64,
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
    /// LG-021: watch mirror of `shutting_down` so long-parked monitors
    /// (tray tooltip loop) wake promptly at quit instead of sleeping
    /// through their idle timeout while holding strong Arcs.
    pub(in crate::core) shutdown_tx: watch::Sender<bool>,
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

    /// Like [`new`](Self::new), but seeds the persister's seal cache with `seal_seed`
    /// (plaintext referrer -> loaded `dpapi1:` blob; LG-R15-003b, see
    /// `PersistedState::load_from_with_notice_and_seal_seed`).
    pub fn new_with_seal_seed(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
        seal_seed: HashMap<String, String>,
    ) -> Result<Arc<Self>, EngineError> {
        Self::new_with_timeouts_seeded(
            runtime,
            config,
            persisted,
            state_path,
            READ_IDLE_TIMEOUT,
            REQUEST_HEADER_TIMEOUT,
            seal_seed,
        )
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
        Self::new_with_timeouts_seeded(
            runtime,
            config,
            persisted,
            state_path,
            read_idle_timeout,
            header_timeout,
            HashMap::new(),
        )
    }

    pub(in crate::core) fn new_with_timeouts_seeded(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
        read_idle_timeout: Duration,
        header_timeout: Duration,
        seal_seed: HashMap<String, String>,
    ) -> Result<Arc<Self>, EngineError> {
        Self::new_inner(
            runtime,
            config,
            persisted,
            state_path,
            read_idle_timeout,
            header_timeout,
            config
                .max_connection_secs
                .filter(|&secs| secs > 0)
                .map(Duration::from_secs),
            seal_seed,
        )
    }

    #[cfg(test)]
    pub(in crate::core) fn new_with_timeouts_and_budget(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
        read_idle_timeout: Duration,
        header_timeout: Duration,
        connection_time_budget: Option<Duration>,
    ) -> Result<Arc<Self>, EngineError> {
        Self::new_inner(
            runtime,
            config,
            persisted,
            state_path,
            read_idle_timeout,
            header_timeout,
            connection_time_budget,
            HashMap::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_inner(
        runtime: tokio::runtime::Handle,
        config: &Config,
        persisted: PersistedState,
        state_path: PathBuf,
        read_idle_timeout: Duration,
        header_timeout: Duration,
        connection_time_budget: Option<Duration>,
        seal_seed: HashMap<String, String>,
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
        // URL/referrer. Scrub them at load so the next save cannot re-persist credentials.
        // Fail closed: a persisted row never (re)acquires a credential here — deriving
        // `url_auth_header` from the stored URL would resurrect exactly the credential
        // the state loader dropped, and a hand-planted state URL could plant one.
        // Only `had_url_auth` survives; the row then runs unauthenticated
        // (and fails cleanly on 401) unless re-added with the credential.
        let mut persisted_items = persisted.items;
        for item in &mut persisted_items {
            let (clean_url, auth) = sanitize_stored_url(&item.url);
            item.url = clean_url;
            item.had_url_auth = item.had_url_auth || auth.is_some();
            item.url_auth_header = None;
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
            content_revision: 0,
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
            persisted_extra: persisted.extra,
            state_load_blocked: persisted.load_blocked,
        };

        let initial_snapshot = build_snapshot(&initial_state, throttle.limit_bps());
        let (snapshot_tx, _) = watch::channel(initial_snapshot);
        let state = Arc::new(Mutex::new(initial_state));
        let state_save_lock = Arc::new(Mutex::new(()));
        let state_persister = StatePersister::new_with_seal_seed(
            Arc::clone(&state),
            state_path,
            Arc::clone(&state_save_lock),
            seal_seed,
        )?;

        Ok(Arc::new(Self {
            runtime,
            transfer_client: Arc::new(RwLock::new(transfer_client)),
            proxy_error: RwLock::new(proxy_error),
            read_idle_timeout,
            header_timeout,
            connection_time_budget: AtomicU64::new(
                connection_time_budget
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            ),
            throttle,
            host_caps: Arc::new(Mutex::new(HashMap::new())),
            state,
            state_persister,
            persist_jobs_in_flight: Arc::new(AtomicUsize::new(0)),
            deletion_jobs_in_flight: Arc::new(AtomicUsize::new(0)),
            zip_jobs_in_flight: Arc::new(AtomicUsize::new(0)),
            power_firing: Arc::new(AtomicBool::new(false)),
            shutting_down: Arc::new(AtomicBool::new(false)),
            shutdown_tx: watch::channel(false).0,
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
        // Recover a poisoned lock like `transfer_http_client` does: silently
        // dropping the update would report success while the old error (or a
        // stale cleared state) stays in force.
        let mut guard = self
            .proxy_error
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = message;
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
        // Same poison recovery as `set_proxy_error`: a poisoned client lock
        // must not silently keep the old client (e.g. direct connections)
        // while `set_proxy` reports success and clears the proxy error.
        let mut guard = self
            .transfer_client
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = next_transfer;
        drop(guard);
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

    /// Revalidates a cached Remote-ZIP index with one tail range fetch (PREVCACHE-001),
    /// under the same `zip_jobs_in_flight` guard as inspection/extraction. Returns the
    /// refreshed validator/total; any probe failure maps to the same redacted `String`
    /// error shape as [`Self::inspect_remote_zip`] and the caller falls back to a full
    /// inspection (which the cancel watch aborts at once when the preview was closed).
    pub async fn revalidate_remote_zip(
        &self,
        url: &str,
        headers: &HeaderMap,
        cancel: &tokio::sync::watch::Receiver<()>,
        cached_validator: Option<&str>,
        cached_total: Option<u64>,
    ) -> Result<(Option<String>, Option<u64>), String> {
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
        remote_zip::revalidate_remote_zip(
            &client,
            url,
            headers,
            cancel,
            cached_validator,
            cached_total,
        )
        .await
        .map_err(|err| redact_log_text(&err.to_string()))
    }

    /// Extracts the selected entries of a remote ZIP directly through Ranged requests.
    /// Each entry carries its previewed display path (LG-R19-001) — the dedup fate
    /// computed over ALL accepted entries — so extraction lands files at the
    /// previewed names even for a subset selection.
    #[allow(clippy::too_many_arguments)]
    pub async fn extract_remote_zip_entries(
        &self,
        url: &str,
        headers: &HeaderMap,
        cancel: &tokio::sync::watch::Receiver<()>,
        entries: &[(RemoteZipEntry, Arc<str>)],
        validator: Option<&str>,
        expected_total: Option<u64>,
        dest_root: PathBuf,
        trusted_base: PathBuf,
    ) -> Result<ZipExtractionOutcome, ZipExtractError> {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return Err(ZipExtractError::Other("shutting down".to_string()));
        }
        if let Some(message) = self.proxy_config_error() {
            return Err(ZipExtractError::Other(format!(
                "Remote-ZIP extraction is blocked until the proxy configuration is fixed: {message}"
            )));
        }
        // LG-R20-004: single-flight gate. The CAS claims the counter 0 -> 1
        // atomically, so a reopen+extract during a draining job (or a second
        // extraction racing this one) is refused with a visible busy message
        // instead of extracting concurrently into the same destination —
        // the claim loop would only have shifted the second batch's names.
        // No queue: the caller retries once the counter drains back to 0.
        if self
            .zip_jobs_in_flight
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ZipExtractError::Busy);
        }
        if self.shutting_down.load(Ordering::SeqCst)
            || self.power_firing.load(Ordering::SeqCst)
            || self.final_flush_done.load(Ordering::SeqCst)
        {
            self.zip_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err(ZipExtractError::Other("shutting down".to_string()));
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
            trusted_base: &trusted_base,
            zone: zone.as_ref(),
        };
        remote_zip::extract_entries_with_display_paths(
            &client,
            url,
            headers,
            entries,
            destination,
            validator,
            expected_total,
            cancel,
        )
        .await
        // LG-009: see 'inspect_remote_zip'. LG-R20-002: keep a partial
        // extraction's kept count + folder structured (cause redacted) so the
        // main view can surface it after the preview is gone.
        .map_err(|err| match err {
            remote_zip::RemoteZipError::PartialExtraction {
                kept,
                skipped_existing,
                folder,
                cause,
            } => ZipExtractError::Partial {
                kept,
                skipped_existing,
                folder,
                cause: redact_log_text(&cause.to_string()),
            },
            other => ZipExtractError::Other(redact_log_text(&other.to_string())),
        })
    }

    /// Returns a completed item matching `url` whose destination file still exists on disk.
    pub fn find_existing_completed(&self, url: &str) -> Option<Arc<DownloadItem>> {
        // AIO P3-7: compare the shared canonical form so a fragment or default
        // port in the lookup URL does not make the same resource look new.
        // LG-R16-004: plain equality against the stored URL suffices — every
        // stored row already carries the canonical form (ingestion stores
        // `parsed.to_string()` with userinfo/fragment stripped in
        // `queue.rs`, relink stores the same form in `relink.rs`, and load
        // rewrites every row through `sanitize_stored_url` here; see the
        // proof at `find_unfinished_duplicate` in `queue.rs`, LG-R15-002),
        // so per-row `canonical_url` re-parsing can never match a row the
        // plain comparison misses. Arc clones replace deep `DownloadItem`
        // clones (LG-005 rows are individually Arc-shared).
        let normalized = canonical_url(url)?;
        // WHY: `is_file()` is disk I/O; collect the matches under the lock and probe the
        // filesystem only after the guard is dropped (this runs on the UI thread).
        let candidates: Vec<Arc<DownloadItem>> = {
            let guard = self.state.lock().ok()?;
            guard
                .items
                .iter()
                .filter(|item| {
                    matches!(
                        item.status,
                        DownloadStatus::Finalizing | DownloadStatus::Completed
                    ) && item.url == normalized
                })
                .cloned()
                .collect()
        };
        candidates.into_iter().find(|item| {
            // Proof, not mere existence: a same-name foreign file, a
            // planted symlink, or a truncated leftover must not count as
            // "already downloaded". The target must be a regular
            // non-reparse file whose size matches the recorded total
            // (or downloaded count) when one is known.
            if crate::core::archive::is_reparse_or_symlink(&item.target_path) {
                return false;
            }
            let Ok(meta) = std::fs::symlink_metadata(&item.target_path) else {
                return false;
            };
            if !meta.is_file() {
                return false;
            }
            match item.total_bytes {
                Some(total) => meta.len() == total,
                None => item.downloaded_bytes == 0 || meta.len() == item.downloaded_bytes,
            }
        })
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

    /// LG-R18-005: the sanitized subfolder of the site rule matching `url`,
    /// mirroring intake's `new_download_dir` composition (`site_rules` rule
    /// subfolder via `site_rule_subfolder_path`). `None` when no rule matches
    /// or the rule carries no/invalid subfolder — callers then keep their
    /// existing default folder.
    pub fn matching_rule_subfolder(&self, url: &str) -> Option<std::path::PathBuf> {
        let parsed = Url::parse(url.trim()).ok()?;
        let guard = self.state.lock().ok()?;
        matching_site_rule(&guard.site_rules, &parsed)
            .and_then(|r| r.subfolder.as_deref())
            .and_then(site_rule_subfolder_path)
    }

    pub(in crate::core) fn record_host_throttle(&self, url: &str, cap_segments: u8) {
        record_host_cap(&self.host_caps, url, cap_segments);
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

    pub(in crate::core) fn connection_time_budget(&self) -> Option<Duration> {
        match self.connection_time_budget.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(Duration::from_millis(ms)),
        }
    }

    pub fn set_connection_time_budget(&self, max_connection_secs: Option<u64>) {
        let ms = match max_connection_secs {
            None | Some(0) => 0,
            Some(secs) => secs
                .clamp(
                    crate::config::MIN_MAX_CONNECTION_SECS,
                    crate::config::MAX_MAX_CONNECTION_SECS,
                )
                .saturating_mul(1_000),
        };
        self.connection_time_budget.store(ms, Ordering::Relaxed);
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
}
